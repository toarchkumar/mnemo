//! `mnemo inspect`: local browser inspector with 1-click decision confirmation
//! (pass `--read-only` or set `MNEMO_INSPECT_READ_ONLY=1` to disable writes).
//!
//! **How it reads.** Page load and "Reload" open the file read-only once, read
//! everything the views show into memory, and close the handle, so it holds no
//! lock between reads and never blocks a writer. Keyword search runs over what
//! was read ([`mnemo_engine::KeywordIndex`], the same tokenizer and BM25 as
//! v9's keyword recall), so it needs no embedder and works on v8 files too.
//!
//! **How it serves.** A small HTTP/1.1 server on `std::net::TcpListener`,
//! bound to `127.0.0.1` only. The printed URL carries a one-time code,
//! which the page exchanges once (`/api/session`) for the random session
//! token; every data request must carry that token, and every request a single
//! `Host` header naming the loopback address and this port (against DNS
//! rebinding and other sites' pages). Only `GET` is served on read routes, and
//! `POST /api/confirm` (enabled by default when the file is writable; disabled
//! with `--read-only`, `MNEMO_INSPECT_READ_ONLY=1`, or read-only file perms)
//! acquires a `SharedMnemo` write window solely for a single-record confirm
//! click behind 5-layer CSRF defense (exact loopback `Host`, strict
//! `Content-Type: application/json` with zero CORS headers, exact `Origin` +
//! `Sec-Fetch-Site: same-origin`, constant-time `X-Mnemo-Token` header rejecting
//! `?t=` on POST, and a bounded <=4 KiB `{"id":"<ulid>"}` body). The page is
//! one static HTML file compiled in (`inspect.html`).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use mnemo_engine::{
    classify_memory, AgentSnapshot, Alive, ConfirmOpts, CoordinationSnapshot, EpistemicState,
    EssenceScope, KeywordIndex, Memory, Mnemo, MnemoError, Scope, Ulid, MNEMO_META_CONFIRMED_AT,
    MNEMO_META_CONFIRMED_BY, MNEMO_META_CONFIRMED_VIA, MNEMO_META_INVALID_AT, MNEMO_META_KEY,
    MNEMO_META_KIND, MNEMO_META_KIND_TURN, MNEMO_META_MARKERS_ONLY, MNEMO_META_SUPERSEDED_BY,
    MNEMO_META_THREAD,
};
use serde_json::{json, Map, Value};

/// The page, compiled in: no build step and no files beside the binary.
const PAGE: &str = include_str!("inspect.html");

/// The byte budget for each essence render (the views show it whole).
const ESSENCE_BUDGET: usize = 64 * 1024;

/// The most memories one `/api/memories` page returns.
const MAX_PAGE: usize = 1000;

/// The longest request head read, in bytes.
const MAX_HEAD: usize = 16 * 1024;

/// Maximum POST `/api/confirm` body size (4 KiB; `REV-031.1` layer 5).
const MAX_CONFIRM_BODY: usize = 4 * 1024;

/// Determine whether 1-click `POST /api/confirm` should be enabled (`REV-031.1`):
/// disabled when `--read-only` is passed, `MNEMO_INSPECT_READ_ONLY` is set to a
/// truthy value (`1`, `true`, `yes`, `on`), or the target `.mnemo` file is not
/// writable by this process.
pub fn can_enable_confirm(path: &str, cli_read_only: bool) -> bool {
    if cli_read_only {
        return false;
    }
    if let Ok(v) = std::env::var("MNEMO_INSPECT_READ_ONLY") {
        let t = v.trim().to_ascii_lowercase();
        if !t.is_empty() && !matches!(t.as_str(), "0" | "false" | "off" | "no") {
            return false;
        }
    }
    if path.ends_with(":ro") {
        return false;
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .is_ok()
}

/// What unlocks the file (12.3: the engine's, from `mnemo_engine::keys`).
/// Both are wiped from memory when dropped.
pub use mnemo_engine::keys::Secret;

/// A raw key from `--key-file`: 32 bytes as they are, 64 hex digits, or a
/// recovery code. 12.3: on Unix the file must be this user's, with no access
/// for group or others (`mnemo_engine::keys::read_key_file`).
pub fn read_key_file(path: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    mnemo_engine::keys::read_key_file(path).map_err(|e| e.to_string())
}

/// One version of a keyed fact, oldest first in its chain.
struct Version {
    id: String,
    content: String,
    created_at: i64,
    /// When it stopped being current (`None` for the current one).
    invalid_at: Option<i64>,
    /// The next version (`_mnemo.superseded_by`).
    superseded_by: Option<String>,
    /// Epistemic state label (`fact`, `unconfirmed`, `hypothesis`, `stale`, `superseded`).
    epistemic: String,
    /// Pre-formatted epistemic badge (`[Fact | ...]`, `[Unconfirmed]`, etc.).
    epistemic_badge: String,
    /// Whether 1-click confirm is eligible on this version.
    can_confirm: bool,
}

/// Put a key's versions in supersession order, oldest first, by following
/// the `superseded_by` links (ids alone can't: two ULIDs from the same
/// millisecond sort randomly). A version nothing points at starts a chain;
/// chains start in creation order, and anything left over goes last.
fn chain_order(versions: Vec<Version>) -> Vec<Version> {
    let targets: BTreeSet<String> = versions
        .iter()
        .filter_map(|v| v.superseded_by.clone())
        .collect();
    let mut by_id: BTreeMap<String, Version> =
        versions.into_iter().map(|v| (v.id.clone(), v)).collect();
    let mut starts: Vec<(i64, String)> = by_id
        .values()
        .filter(|v| !targets.contains(&v.id))
        .map(|v| (v.created_at, v.id.clone()))
        .collect();
    starts.sort();
    let mut out = Vec::new();
    for (_, id) in starts {
        let mut next = Some(id);
        while let Some(v) = next.and_then(|id| by_id.remove(&id)) {
            next = v.superseded_by.clone();
            out.push(v);
        }
    }
    let mut rest: Vec<Version> = by_id.into_values().collect();
    rest.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
    out.extend(rest);
    out
}

/// One thread: its essence render and its turn archive.
struct Thread {
    id: String,
    essence: String,
    essence_items: usize,
    turns: Vec<Value>,
}

/// Everything the views show, read in one pass.
pub struct Loaded {
    about: Value,
    /// Every live record except thread turns, by id.
    memories: Vec<Value>,
    contents: KeywordIndex,
    /// The agents of `memories`, sorted.
    agents: Vec<String>,
    /// `(key, owner)` → versions, oldest first. The owner is the agent for
    /// a private key and empty for a shared one.
    keys: BTreeMap<(String, String), Vec<Version>>,
    threads: Vec<Thread>,
    project_essence: Option<String>,
    snapshots: Value,
    /// v0.18.1 (INSPECT-COORD): the review findings, ordered by id as
    /// `finding list` orders them.
    findings: Vec<Value>,
    /// v0.18.1 (INSPECT-COORD): the tasks, in `task list`'s order.
    tasks: Vec<Value>,
    /// v0.22.1 (spec.v0212-inspect): non-private messages, newest first.
    messages: Vec<Value>,
    /// Sorted unique sender/recipient names across `messages`.
    message_agents: Vec<String>,
    /// v0.22.1 (REV-024.5): shared read-only coordination snapshot (live
    /// waiter sidecars refreshed without reopening the file).
    coordination: CoordinationSnapshot,
    /// v0.22.1 (spec.v0212-inspect): precomputed `/api/size` breakdown.
    size: Value,
    /// v0.22.1 (spec.v0212-inspect): precomputed `/api/overview` payload.
    overview: Value,
    /// File stamp read immediately before opening, so idle auto-refresh skips
    /// redundant KDF when the file hasn't changed.
    file_stamp: Option<String>,
    loaded_at: i64,
    load_ms: u64,
}

/// When a finding or task last changed: its last history entry, else when
/// it was added.
fn last_change(history: &[Value], created_at: i64) -> i64 {
    history
        .last()
        .and_then(|h| h.get("at"))
        .and_then(Value::as_i64)
        .unwrap_or(created_at)
}

/// v0.18.1: a finding for the Findings tab. An unverified `SECURITY`
/// finding is `private`; the page is the owner's own, so it's shown, marked.
fn finding_json(m: &Memory, f: &mnemo_engine::Finding) -> Value {
    json!({
        "id": f.id,
        "record_id": f.record_id.to_string(),
        "batch": f.batch,
        "category": f.category,
        "priority": f.priority,
        "status": f.status,
        "title": f.title,
        "body": f.body,
        "refs": f.refs,
        "author": f.author,
        "triage": f.triage,
        "triaged_by": f.triaged_by,
        "verified_ref": f.verified_ref,
        "verified_by": f.verified_by,
        "private": mnemo_engine::visibility_of(m) == "private",
        "created_at": f.created_at,
        "updated_at": last_change(&f.history, f.created_at),
        "history": f.history,
    })
}

/// v0.18.1: a task for the Tasks tab.
fn task_json(t: &mnemo_engine::Task) -> Value {
    json!({
        "slug": t.slug,
        "record_id": t.id.to_string(),
        "title": t.title,
        "body": t.body,
        "status": t.status,
        "owner": t.owner,
        "creator": t.creator,
        "role": t.role,
        "after": t.after,
        "refs": t.refs,
        "pre_approved": t.pre_approved,
        "created_at": t.created_at,
        "updated_at": last_change(&t.history, t.created_at),
        "history": t.history,
    })
}

/// The order the Findings tab counts statuses in.
const FINDING_STATUS_ORDER: [&str; 6] = [
    "open",
    "needs-user",
    "accepted",
    "deferred",
    "rejected",
    "verified",
];

/// The order the Tasks tab counts statuses in.
const TASK_STATUS_ORDER: [&str; 5] = ["queued", "active", "blocked", "ready", "done"];

/// How many of `items` have each status, in `order`, then any other status
/// by name; statuses with none are left out.
fn status_counts(items: &[Value], order: &[&str]) -> Value {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for v in items {
        *counts
            .entry(v["status"].as_str().unwrap_or("").to_string())
            .or_default() += 1;
    }
    let mut out: Vec<Value> = Vec::new();
    for s in order {
        if let Some(n) = counts.remove(*s) {
            out.push(json!({ "status": s, "count": n }));
        }
    }
    for (s, n) in counts {
        out.push(json!({ "status": s, "count": n }));
    }
    Value::Array(out)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The open error a person can act on.
fn open_error(e: MnemoError) -> String {
    match e {
        // 12.4: the open waited `--wait` first; the error names the holder
        // when it left a note.
        MnemoError::Locked { holder, .. } => match holder {
            Some(h) => format!("a writer has this file open ({h}); try again later"),
            None => "a writer has this file open; close it or try again".to_string(),
        },
        // The inspector never writes, so it can't finish a crashed write.
        MnemoError::NeedsWriteOpen { .. } => "the file has a write to finish (a pending WAL or \
             a torn header) and the inspector never writes; any writer's next call recovers it \
             (a shared handle's next call, or any mnemo write command), then try again"
            .to_string(),
        other => other.to_string(),
    }
}

fn meta_str<'a>(m: &'a Memory, k: &str) -> Option<&'a str> {
    m.metadata.get(k).and_then(Value::as_str)
}

fn memory_json(m: &Memory, eval_now: i64, drifted: &[String]) -> Value {
    let mut r = Map::new();
    r.insert("id".into(), json!(m.id.to_string()));
    r.insert("type".into(), json!(m.memory_type.as_str()));
    r.insert("agent".into(), json!(m.agent_id));
    r.insert(
        "scope".into(),
        json!(match m.scope {
            Scope::Private => "private",
            Scope::Shared => "shared",
        }),
    );
    for (field, k) in [
        ("key", MNEMO_META_KEY),
        ("thread", MNEMO_META_THREAD),
        ("kind", MNEMO_META_KIND),
        ("superseded_by", MNEMO_META_SUPERSEDED_BY),
        ("confirmed_by", MNEMO_META_CONFIRMED_BY),
        ("confirmed_via", MNEMO_META_CONFIRMED_VIA),
    ] {
        if let Some(v) = meta_str(m, k) {
            r.insert(field.into(), json!(v));
        }
    }
    if let Some(t) = m.metadata.get(MNEMO_META_INVALID_AT) {
        r.insert("invalid_at".into(), t.clone());
    }
    if let Some(t) = m.metadata.get(MNEMO_META_CONFIRMED_AT) {
        r.insert("confirmed_at".into(), t.clone());
    }
    // v0.26.0 (`REV-031.1`, `REV-031.3`): epistemic provenance classification
    // and 1-click confirm eligibility (live non-system Unconfirmed/Hypothesis).
    let is_system = m.metadata.contains_key(MNEMO_META_KIND)
        || m.metadata
            .get("scaffold")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    if !is_system {
        let ep = classify_memory(m, eval_now, drifted);
        let can_confirm = matches!(ep, EpistemicState::Unconfirmed | EpistemicState::Hypothesis);
        r.insert("epistemic".into(), json!(ep.label()));
        r.insert("epistemic_badge".into(), json!(ep.badge()));
        r.insert("can_confirm".into(), json!(can_confirm));
    } else {
        r.insert("can_confirm".into(), json!(false));
    }
    // 13a (13.5): the inspector shows every level, private ones badged.
    if mnemo_engine::visibility_of(m) == "private" {
        r.insert("private".into(), json!(true));
    }
    // v0.21.0 (13.7): a record a merge flagged.
    if mnemo_engine::is_merge_conflict(m) {
        r.insert("conflict".into(), json!(true));
    }
    if let Some(s) = &m.session_id {
        r.insert("session".into(), json!(s));
    }
    r.insert("created_at".into(), json!(m.created_at));
    r.insert("accessed_at".into(), json!(m.accessed_at));
    r.insert("access_count".into(), json!(m.access_count));
    r.insert(
        "importance".into(),
        format!("{}", m.importance)
            .parse::<f64>()
            .map(|x| json!(x))
            .unwrap_or(Value::Null),
    );
    if let Some(t) = m.ttl_secs {
        r.insert("ttl_secs".into(), json!(t));
    }
    r.insert("metadata".into(), Value::Object(m.metadata.clone()));
    r.insert("content".into(), json!(m.content));
    Value::Object(r)
}

/// Whether a saved turn holds only tool/thinking placeholders (`[tool_use ...]`).
fn is_placeholder_turn(m: &Memory) -> bool {
    if m.metadata
        .get(MNEMO_META_MARKERS_ONLY)
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    let mut any = false;
    for line in m.content.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if !(l.starts_with('[') && l.ends_with(']') && l.len() >= 2) {
            return false;
        }
        any = true;
    }
    any
}

/// First non-empty line, trimmed and capped to `max_chars` characters.
fn first_line(s: &str, max_chars: usize) -> String {
    let line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if line.chars().count() <= max_chars {
        line
    } else {
        let mut out: String = line.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Path shown in the Brain picker: relative to cwd when inside it, else the file name.
fn display_path(path: &str) -> String {
    let p = Path::new(path);
    if let Ok(cwd) = std::env::current_dir() {
        if let Ok(rel) = p.strip_prefix(&cwd) {
            let s = rel.display().to_string();
            if !s.is_empty() {
                return s;
            }
        }
        if let (Ok(cp), Ok(cc)) = (std::fs::canonicalize(p), std::fs::canonicalize(&cwd)) {
            if let Ok(rel) = cp.strip_prefix(&cc) {
                let s = rel.display().to_string();
                if !s.is_empty() {
                    return s;
                }
            }
        }
    }
    p.file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

/// Plain-English live status label and severity for an agent.
fn agent_status_label(a: &AgentSnapshot) -> (&'static str, String) {
    if !a.active_tasks.is_empty() {
        return ("working", "working".to_string());
    }
    if let Some(w) = &a.waiter {
        if w.state == "held:cooldown" || a.cooldown_remaining_secs > 0 {
            let secs = a.cooldown_remaining_secs.max(1);
            return ("paused", format!("paused cooldown {secs}s"));
        }
        if w.state == "held:paused" {
            return ("paused", "paused by user".to_string());
        }
        if w.state == "held:rate_limit" {
            return ("paused", "paused hourly limit".to_string());
        }
        if w.state == "held:pair_burst" {
            return ("paused", "paused burst limit".to_string());
        }
        if w.state == "held:hop_cap" {
            return ("paused", "paused hop limit".to_string());
        }
        if w.state.starts_with("held:") {
            return ("paused", "paused guardrail".to_string());
        }
        return ("waiting", "waiting".to_string());
    }
    if a.cooldown_remaining_secs > 0 {
        return (
            "paused",
            format!("paused cooldown {}s", a.cooldown_remaining_secs),
        );
    }
    if a.alive == Alive::Yes {
        return ("working", "working".to_string());
    }
    ("offline", "offline".to_string())
}

/// Detect the workspace root for a brain path (e.g. `<repo>/.git/mnemo/project.mnemo`,
/// an external brain bound in `~/.mnemo/workspaces.json`,
/// `<workspace>/.mnemo[.nosync]/project.mnemo`, or a `.mnemo` file inside a
/// workspace) so `inspect::load` can check ref drift (`RB-026.5`, `REV-048.1`,
/// `REV-050.1`, `RB-033.3`).
fn detect_brain_workdir(path: &Path) -> Option<std::path::PathBuf> {
    let abs = mnemo_engine::workspaces::canonicalize_allowing_missing(path);
    // 1. Direct `<repo>/.git/mnemo/project.mnemo` layout.
    if abs.file_name().and_then(|s| s.to_str()) == Some(super::project::FILE) {
        if let Some(mnemo_dir) = abs.parent() {
            if mnemo_dir.file_name().and_then(|s| s.to_str()) == Some(super::project::DIR) {
                if let Some(git_dir) = mnemo_dir.parent() {
                    if git_dir.file_name().and_then(|s| s.to_str()) == Some(".git") {
                        if let Some(root) = git_dir.parent() {
                            return Some(root.to_path_buf());
                        }
                    }
                }
            }
        }
    }
    // 2. Explicit `~/.mnemo/workspaces.json` reverse lookup takes precedence
    //    over generic `.mnemo` / `.git` ancestor heuristics (`RB-033.3`), so a
    //    custom brain folder like `/Volumes/SSD/.mnemo/brains/finance.mnemo`
    //    resolves its bound workspace root rather than `/Volumes/SSD`.
    if let Ok(Some(root)) = mnemo_engine::workspaces::reverse_lookup(&abs) {
        return Some(root);
    }
    // 3. Fallback ancestor walk for `<workspace>/.mnemo[.nosync]/project.mnemo`
    //    or brains placed inside a git repo / workspace.
    let mut cur = abs.parent();
    while let Some(dir) = cur {
        if dir.file_name().and_then(|s| s.to_str()) == Some(".git") {
            if let Some(root) = dir.parent() {
                return Some(root.to_path_buf());
            }
        }
        if matches!(
            dir.file_name().and_then(|s| s.to_str()),
            Some(super::project::WORKSPACE_DIR) | Some(super::project::WORKSPACE_DIR_NOSYNC)
        ) {
            if let Some(root) = dir.parent() {
                if !mnemo_engine::is_home_or_root(root) {
                    return Some(root.to_path_buf());
                }
            }
        }
        cur = dir.parent();
    }
    let mut cur = abs.parent();
    while let Some(dir) = cur {
        if let Some(root) = super::project::workspace_root_fast(dir) {
            return Some(root);
        }
        cur = dir.parent();
    }
    None
}

/// Open `path` read-only, read everything, and close it. The open waits
/// up to `--wait` for a writer (12.4), alongside other readers.
pub fn load(path: &str, secret: &Secret) -> Result<Loaded, String> {
    let started = Instant::now();
    // Read file_stamp BEFORE opening (matching wait.rs invariant).
    let file_stamp = Mnemo::file_stamp(Path::new(path));
    let mut db = match secret {
        Secret::Passphrase(p) => Mnemo::open_read_only_waiting(path, p, crate::wait_opts()),
        Secret::Key(k) => Mnemo::open_read_only_waiting_with_key(path, k, crate::wait_opts()),
    }
    .map_err(open_error)?;
    let e = |e: MnemoError| e.to_string();

    let stats = db.stats().map_err(e)?;
    let summary = db.stats_summary();
    let identity = db.embedder_identity().map_err(e)?;
    let briefing = db.about_in(mnemo_engine::VisibilitySet::ALL).map_err(e)?;
    // A file from before EMBED-ID-1 records no identity; its manifest may
    // still name the embedder.
    let manifest_embedder = briefing
        .iter()
        .find(|m| meta_str(m, "topic") == Some("manifest"))
        .and_then(|m| m.metadata.get("embedder").cloned());
    let onboarding: Vec<Value> = briefing
        .iter()
        .map(|m| {
            json!({
                "id": m.id.to_string(),
                "topic": meta_str(m, "topic"),
                "content": m.content,
            })
        })
        .collect();
    let cache = db.cache_stats(None);
    let coordination = db.coordination_snapshot(None).map_err(e)?;
    let stale_records = db.stale().map_err(e)?;
    // RB-026.5: compute git-ref drift when inspecting a repo brain so
    // ref-drifted memories render `[Stale | drifted]` and count in
    // `overview.epistemic.stale`.
    let drifted_map: BTreeMap<Ulid, Vec<String>> = match detect_brain_workdir(Path::new(path)) {
        Some(ref root) => db.stale_refs(root).unwrap_or_default().into_iter().fold(
            BTreeMap::new(),
            |mut acc, s| {
                acc.entry(s.id).or_default().push(s.what);
                acc
            },
        ),
        None => BTreeMap::new(),
    };
    let all = db.memories().map_err(e)?;
    let eval_now = now();

    let mut thread_ids: BTreeSet<String> = BTreeSet::new();
    let mut essence_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut project_items = 0usize;
    let mut thread_essence_total = 0usize;
    let mut total_turns = 0usize;
    let mut marker_only_turns = 0usize;
    let mut keys: BTreeMap<(String, String), Vec<Version>> = BTreeMap::new();
    let mut shown: Vec<&Memory> = Vec::new();
    for m in &all {
        let kind = meta_str(m, MNEMO_META_KIND);
        if let Some(t) = meta_str(m, MNEMO_META_THREAD) {
            thread_ids.insert(t.to_string());
            if kind == Some("essence") {
                *essence_counts.entry(t.to_string()).or_default() += 1;
                thread_essence_total += 1;
            }
        }
        if kind == Some("essence") && meta_str(m, MNEMO_META_THREAD).is_none() {
            project_items += 1;
        }
        if kind == Some(MNEMO_META_KIND_TURN) {
            total_turns += 1;
            if is_placeholder_turn(m) {
                marker_only_turns += 1;
            }
            continue;
        }
        if let Some(k) = meta_str(m, MNEMO_META_KEY) {
            let owner = match m.scope {
                Scope::Private => m.agent_id.clone(),
                Scope::Shared => String::new(),
            };
            let drifted = drifted_map.get(&m.id).map(Vec::as_slice).unwrap_or(&[]);
            let ep = classify_memory(m, eval_now, drifted);
            let can_confirm = !m.metadata.contains_key(MNEMO_META_KIND)
                && matches!(ep, EpistemicState::Unconfirmed | EpistemicState::Hypothesis);
            keys.entry((k.to_string(), owner))
                .or_default()
                .push(Version {
                    id: m.id.to_string(),
                    content: m.content.clone(),
                    created_at: m.created_at,
                    invalid_at: m
                        .metadata
                        .get(MNEMO_META_INVALID_AT)
                        .and_then(Value::as_i64),
                    superseded_by: meta_str(m, MNEMO_META_SUPERSEDED_BY).map(str::to_string),
                    epistemic: ep.label().to_string(),
                    epistemic_badge: ep.badge(),
                    can_confirm,
                });
        }
        shown.push(m);
    }
    shown.sort_by_key(|m| m.id);
    let keys: BTreeMap<(String, String), Vec<Version>> = keys
        .into_iter()
        .map(|(k, vs)| (k, chain_order(vs)))
        .collect();
    // RB-003.7: build what the views keep, then let the records (vectors
    // and all) go before the thread turns are read, so the peak doesn't
    // hold both.
    // v0.18.1 (INSPECT-COORD): findings and tasks, parsed from the records
    // already read (the same parsers `finding list` and `task list` use).
    let mut finding_rows: Vec<(mnemo_engine::Finding, &Memory)> = all
        .iter()
        .filter_map(|m| mnemo_engine::Finding::from_memory(m).map(|f| (f, m)))
        .collect();
    finding_rows.sort_by_key(|(f, _)| f.sort_key());
    let findings: Vec<Value> = finding_rows
        .iter()
        .map(|(f, m)| finding_json(m, f))
        .collect();
    drop(finding_rows);
    // In the file's order, as `task list` lists them (the order they were
    // added; a change keeps a task's place). Not by id: two ids from the
    // same millisecond aren't ordered.
    let raw_tasks: Vec<mnemo_engine::Task> = all
        .iter()
        .filter_map(mnemo_engine::Task::from_memory)
        .collect();
    let tasks: Vec<Value> = raw_tasks.iter().map(task_json).collect();

    // v0.22.1: non-private messages, newest first.
    let mut raw_messages: Vec<mnemo_engine::Message> = all
        .iter()
        .filter(|m| mnemo_engine::visibility_of(m) != "private")
        .filter_map(mnemo_engine::Message::from_memory)
        .collect();
    raw_messages.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
    let mut msg_agent_set: BTreeSet<String> = BTreeSet::new();
    let mut msg_unread = 0usize;
    let mut msg_delivered = 0usize;
    let mut msg_acked = 0usize;
    let messages: Vec<Value> = raw_messages
        .iter()
        .map(|m| {
            if !m.from.is_empty() {
                msg_agent_set.insert(m.from.clone());
            }
            if !m.to.is_empty() {
                msg_agent_set.insert(m.to.clone());
            }
            if m.status == "unread" {
                msg_unread += 1;
            } else if m.status == "acked" {
                msg_acked += 1;
            }
            if m.delivery != "sent" {
                msg_delivered += 1;
            }
            json!({
                "id": m.id.to_string(),
                "from": m.from,
                "to": m.to,
                "subject": m.subject,
                "body": m.body,
                "status": m.status,
                "delivery": m.delivery,
                "refs": m.refs,
                "hops": m.hops,
                "created_at": m.created_at,
                "acked_at": m.acked_at,
            })
        })
        .collect();
    let message_agents: Vec<String> = msg_agent_set.into_iter().collect();

    // v0.22.1: 10 newest changes across facts, decisions, statuses, messages,
    // and task moves (non-private only).
    let mut recent_items: Vec<(i64, String, String, String)> = Vec::new();
    for m in &shown {
        if mnemo_engine::visibility_of(m) == "private" {
            continue;
        }
        let kind = meta_str(m, MNEMO_META_KIND);
        if kind.is_some() {
            continue;
        }
        if meta_str(m, MNEMO_META_SUPERSEDED_BY).is_some() {
            continue;
        }
        if let Some(k) = meta_str(m, MNEMO_META_KEY) {
            let label = if k.starts_with("decision.") {
                "decision"
            } else if k.starts_with("status.") {
                "status"
            } else if k.starts_with("spec.") {
                "spec"
            } else if k.starts_with("report.") {
                "report"
            } else {
                "fact"
            };
            recent_items.push((
                m.created_at,
                label.to_string(),
                k.to_string(),
                first_line(&m.content, 140),
            ));
        } else {
            recent_items.push((
                m.created_at,
                "fact".to_string(),
                m.agent_id.clone(),
                first_line(&m.content, 140),
            ));
        }
    }
    for m in &raw_messages {
        recent_items.push((
            m.created_at,
            "message".to_string(),
            format!("{} → {}", m.from, m.to),
            format!("{} ({})", first_line(&m.subject, 120), m.status),
        ));
    }
    for t in &raw_tasks {
        let ts = last_change(&t.history, t.created_at);
        recent_items.push((
            ts,
            "task".to_string(),
            t.slug.clone(),
            format!("{} ({})", first_line(&t.title, 120), t.status),
        ));
    }
    recent_items.sort_by(|a, b| b.0.cmp(&a.0).then(a.2.cmp(&b.2)));
    let recent: Vec<Value> = recent_items
        .into_iter()
        .take(10)
        .map(|(time, kind, name, text)| {
            json!({
                "time": time,
                "kind": kind,
                "name": name,
                "text": text,
            })
        })
        .collect();
    drop(raw_messages);
    drop(raw_tasks);

    let contents = KeywordIndex::new(shown.iter().map(|m| m.content.as_str()));
    let memories: Vec<Value> = shown
        .iter()
        .map(|m| {
            let drifted = drifted_map.get(&m.id).map(Vec::as_slice).unwrap_or(&[]);
            memory_json(m, eval_now, drifted)
        })
        .collect();
    let mut ep_fact = 0usize;
    let mut ep_unconfirmed = 0usize;
    let mut ep_hypothesis = 0usize;
    let mut ep_stale = 0usize;
    let mut ep_superseded = 0usize;
    for m in &memories {
        match m.get("epistemic").and_then(Value::as_str) {
            Some("fact") => ep_fact += 1,
            Some("unconfirmed") => ep_unconfirmed += 1,
            Some("hypothesis") => ep_hypothesis += 1,
            Some("stale") => ep_stale += 1,
            Some("superseded") => ep_superseded += 1,
            _ => {}
        }
    }
    // v0.21.0 (13.7): every record a merge flagged (a merge never flags a
    // turn, so the shown records hold them all).
    let conflict_items: Vec<Value> = memories
        .iter()
        .filter(|m| m.get("conflict").is_some())
        .map(|m| {
            json!({
                "id": m["id"],
                "key": m.get("key").cloned().unwrap_or(Value::Null),
                "agent": m["agent"],
                "created_at": m["created_at"],
                "text": first_line(m["content"].as_str().unwrap_or(""), 120),
            })
        })
        .collect();
    let conflicts = conflict_items.len();
    let agents: Vec<String> = shown
        .iter()
        .map(|m| m.agent_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    drop(shown);
    drop(all);

    let mut threads = Vec::new();
    for id in &thread_ids {
        let essence = db
            .essence(EssenceScope::Thread(id.clone()), ESSENCE_BUDGET)
            .map_err(e)?;
        let turns = db
            .thread_export_turns(id)
            .map_err(e)?
            .iter()
            .map(|t| t.to_json())
            .collect();
        threads.push(Thread {
            id: id.clone(),
            essence,
            essence_items: essence_counts.get(id).copied().unwrap_or(0),
            turns,
        });
    }
    let project = db
        .essence(EssenceScope::Project, ESSENCE_BUDGET)
        .map_err(e)?;
    let snaps: Vec<Value> = db
        .snapshots()
        .iter()
        .map(|s| {
            json!({
                "txn_id": s.txn_id,
                "created_at": s.created_at,
                "memory_count": s.memory_count,
            })
        })
        .collect();
    // v0.22.0: read-only sync summary (never exposes group_key).
    let sync_status = db.sync_status(None, false).map_err(e)?;
    drop(db);

    let sync_json = match sync_status {
        Some(st) => json!({
            "enabled": true,
            "group_id": st.group_id.get(..8).unwrap_or(&st.group_id),
            "replica_id": st.replica_id.get(..8).unwrap_or(&st.replica_id),
            "device_label": st.device_label,
            "peers": st.version_vector.len(),
            "pending_changes": st.pending_changes,
            "conflicts": st.conflict_count,
            "origin_notice": st.origin_notice,
        }),
        None => json!({ "enabled": false }),
    };

    // v0.22.1: `/api/size` breakdown (vectors, records & indexes, snapshot history).
    let bytes_per_vector: u64 = if summary.format_version >= 9 {
        summary.dimensions as u64 * 2 + 4
    } else {
        summary.dimensions as u64 * 4
    };
    let vector_bytes = if summary.format_version >= 9 {
        summary.vector_column_bytes
    } else {
        (summary.memories as u64).saturating_mul(bytes_per_vector)
    }
    .min(summary.file_bytes);
    let snapshot_pinned_bytes = summary
        .snapshot_pinned_bytes
        .min(summary.file_bytes.saturating_sub(vector_bytes));
    let records_and_indexes_bytes = summary
        .file_bytes
        .saturating_sub(vector_bytes)
        .saturating_sub(snapshot_pinned_bytes);
    let real_text_turns = total_turns.saturating_sub(marker_only_turns);
    let marker_only_vector_bytes = (marker_only_turns as u64).saturating_mul(bytes_per_vector);
    let marker_only_ratio = if total_turns == 0 {
        0.0
    } else {
        marker_only_turns as f64 / total_turns as f64
    };
    let show_placeholder_note =
        total_turns > 0 && marker_only_turns.saturating_mul(4) > total_turns;
    let size = json!({
        "file_bytes": summary.file_bytes,
        "vector_bytes": vector_bytes,
        "records_and_indexes_bytes": records_and_indexes_bytes,
        "snapshot_pinned_bytes": snapshot_pinned_bytes,
        "bytes_per_vector": bytes_per_vector,
        "total_turns": total_turns,
        "real_text_turns": real_text_turns,
        "marker_only_turns": marker_only_turns,
        "marker_only_ratio": marker_only_ratio,
        "marker_only_vector_bytes": marker_only_vector_bytes,
        "show_placeholder_note": show_placeholder_note,
    });

    // Findings counts across all findings (matching Findings tab).
    let mut f_open = 0usize;
    let mut f_needs_user = 0usize;
    let mut f_accepted = 0usize;
    let mut f_deferred = 0usize;
    let mut f_rejected = 0usize;
    let mut f_verified = 0usize;
    for f in &findings {
        match f["status"].as_str().unwrap_or("") {
            "open" => f_open += 1,
            "needs-user" => f_needs_user += 1,
            "accepted" => f_accepted += 1,
            "deferred" => f_deferred += 1,
            "rejected" => f_rejected += 1,
            "verified" => f_verified += 1,
            _ => {}
        }
    }
    let f_open_total = f_open + f_needs_user + f_accepted + f_deferred;

    let tc = &coordination.tasks.counts;
    let stale_json: Vec<Value> = stale_records
        .iter()
        .map(|s| {
            json!({
                "id": s.id.to_string(),
                "what": s.what,
                "since": s.since,
                "text": s.text,
                "whose": s.whose,
                "visibility": s.visibility,
            })
        })
        .collect();

    let load_ms = started.elapsed().as_millis() as u64;
    let loaded_at = now();

    let overview = json!({
        "loaded_at": loaded_at,
        "load_ms": load_ms,
        "file_bytes": summary.file_bytes,
        "format_version": summary.format_version,
        "dimensions": summary.dimensions,
        "encrypted": true,
        "snapshots": summary.snapshots_retained,
        "recall_mode": summary.recall_mode.as_str(),
        "epistemic": {
            "fact": ep_fact,
            "unconfirmed": ep_unconfirmed,
            "hypothesis": ep_hypothesis,
            "stale": ep_stale,
            "superseded": ep_superseded,
        },
        "tiles": {
            "facts": {
                "count": coordination.brain.facts,
                "keyed": keys.len(),
            },
            "turns": {
                "total": total_turns,
                "real_text": real_text_turns,
                "marker_only": marker_only_turns,
                "threads": thread_ids.len(),
            },
            "tasks": {
                "open": tc.active + tc.blocked + tc.queued + tc.ready,
                "active": tc.active,
                "blocked": tc.blocked,
                "queued": tc.queued,
                "ready": tc.ready,
                "done": tc.done,
                "total": tc.total,
            },
            "findings": {
                "open_total": f_open_total,
                "open": f_open,
                "needs_user": f_needs_user,
                "accepted": f_accepted,
                "deferred": f_deferred,
                "rejected": f_rejected,
                "verified": f_verified,
                "total": findings.len(),
            },
            "messages": {
                "unread": msg_unread,
                "delivered": msg_delivered,
                "acked": msg_acked,
                "total": messages.len(),
            },
            "essence": {
                "items": project_items + thread_essence_total,
                "project": project_items,
                "threads": thread_essence_total,
            },
        },
        "attention": {
            "active_tasks": coordination.tasks.active.iter().map(|t| json!({
                "slug": t.slug,
                "title": t.title,
                "owner": t.owner,
                "updated_at": t.updated_at,
            })).collect::<Vec<_>>(),
            "blocked_tasks": coordination.tasks.blocked.iter().map(|t| json!({
                "slug": t.slug,
                "title": t.title,
                "owner": t.owner,
                "latest_note": t.latest_note,
                "updated_at": t.updated_at,
            })).collect::<Vec<_>>(),
            "queued_tasks": coordination.tasks.queued.iter().map(|t| json!({
                "slug": t.slug,
                "title": t.title,
                "role": t.role,
                "after": t.after,
            })).collect::<Vec<_>>(),
            "ready_tasks": coordination.tasks.ready.iter().map(|t| json!({
                "slug": t.slug,
                "title": t.title,
                "owner": t.owner,
                "latest_note": t.latest_note,
            })).collect::<Vec<_>>(),
            "conflicts": conflict_items,
            "stale": stale_json,
        },
        "recent": recent,
    });

    let about = json!({
        "path": path,
        "format_version": summary.format_version,
        "recall_mode": summary.recall_mode.as_str(),
        "dimensions": summary.dimensions,
        "memories": summary.memories,
        "tombstoned": summary.deleted,
        "file_bytes": summary.file_bytes,
        "wal_pages": summary.wal_pages,
        "has_index": summary.has_index,
        "vector_column_bytes": summary.vector_column_bytes,
        "created_at": stats.created_at,
        "agents": stats.agents,
        "embedder": identity.map(|i| json!({
            "name": i.name,
            "dimensions": i.dimensions,
            "normalize": i.normalize,
            "query_convention": i.query_convention,
        })),
        "keyword_tokenizer": stats.keyword_tokenizer.map(|k| k.as_str()),
        "manifest_embedder": manifest_embedder,
        "cache": { "entries": cache.entries, "bytes": cache.bytes },
        "onboarding": onboarding,
        "threads": thread_ids.len(),
        "keys": keys.len(),
        "findings": findings.len(),
        "tasks": tasks.len(),
        "messages": messages.len(),
        "conflicts": conflicts,
        "sync": sync_json,
    });
    let snapshots = json!({
        "retained": summary.snapshots_retained,
        "oldest_restorable_at": summary.oldest_restorable_at,
        "pinned_bytes": summary.snapshot_pinned_bytes,
        "list": snaps,
    });
    Ok(Loaded {
        about,
        memories,
        contents,
        agents,
        keys,
        threads,
        // The render has a header even with no items.
        project_essence: (project_items > 0).then_some(project),
        snapshots,
        findings,
        tasks,
        messages,
        message_agents,
        coordination,
        size,
        overview,
        file_stamp,
        loaded_at,
        load_ms,
    })
}

/// One brain held by the inspector (v0.22.1 holds a 1-element list so attached
/// brains in roadmap 4b can add entries without changing any API shape).
struct BrainEntry {
    id: String,
    label: String,
    path: String,
    display_path: String,
    secret: Secret,
    loaded: Loaded,
}

/// The server's state: a list of loaded brains (currently 1: `project`) and
/// what each needs to reload, plus whether 1-click `POST /api/confirm` is enabled.
pub struct State {
    brains: Vec<BrainEntry>,
    confirm_enabled: bool,
}

impl State {
    /// Wrap a first load as the single `project` brain.
    pub fn new(path: String, secret: Secret, loaded: Loaded, confirm_enabled: bool) -> Self {
        let display_path = display_path(&path);
        Self {
            brains: vec![BrainEntry {
                id: "project".to_string(),
                label: "project brain".to_string(),
                path,
                display_path,
                secret,
                loaded,
            }],
            confirm_enabled,
        }
    }

    fn brains_meta(&self) -> Value {
        Value::Array(
            self.brains
                .iter()
                .map(|b| {
                    json!({
                        "id": b.id,
                        "label": b.label,
                        "display_path": b.display_path,
                        "path": b.path,
                    })
                })
                .collect(),
        )
    }

    fn primary_mut(&mut self) -> &mut BrainEntry {
        &mut self.brains[0]
    }
}

/// Bind `127.0.0.1` (a random free port without `port`). Never another
/// interface.
pub fn bind(port: Option<u16>) -> std::io::Result<TcpListener> {
    TcpListener::bind(("127.0.0.1", port.unwrap_or(0)))
}

/// A random token (or link code): 32 bytes from the engine's key generator.
pub fn new_token() -> String {
    Mnemo::generate_key()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What the server and its helper threads share: when the last request
/// with the token came in, and whether the page has been served.
pub struct Watch {
    started: Instant,
    last_secs: AtomicU64,
    page_served: AtomicBool,
}

impl Watch {
    /// A watch that starts now.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            started: Instant::now(),
            last_secs: AtomicU64::new(0),
            page_served: AtomicBool::new(false),
        })
    }

    fn touch(&self) {
        self.last_secs
            .store(self.started.elapsed().as_secs(), Ordering::Relaxed);
    }

    fn idle_for(&self) -> Duration {
        let last = Duration::from_secs(self.last_secs.load(Ordering::Relaxed));
        self.started.elapsed().saturating_sub(last)
    }
}

/// `--idle-timeout`: `30m`, `90s`, `1h`, or a bare number of minutes.
/// `0` means never.
pub fn parse_idle(s: &str) -> Result<Option<Duration>, String> {
    let s = s.trim();
    let (num, unit) = match s.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => s.split_at(i),
        None => (s, "m"),
    };
    let n: u64 = num
        .parse()
        .map_err(|_| format!("--idle-timeout {s:?}: use a number with s, m or h (30m)"))?;
    let per = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => return Err(format!("--idle-timeout {s:?}: use s, m or h (30m)")),
    };
    // RB-004.5 item 3: an unchecked product wrapped (to 0, "never", in a
    // release build). Refuse it instead.
    let secs = n
        .checked_mul(per)
        .ok_or_else(|| format!("--idle-timeout {s:?} is too long (use 0 for never)"))?;
    Ok((secs > 0).then(|| Duration::from_secs(secs)))
}

/// Accept connections until the process stops, one thread each. With
/// `idle`, the server stops once no request carrying the token has come in
/// for that long: it wipes the secret, drops what it read, and exits.
pub fn serve(
    listener: TcpListener,
    token: String,
    code: String,
    state: Arc<Mutex<State>>,
    watch: Arc<Watch>,
    idle: Option<Duration>,
) -> std::io::Result<()> {
    let port = listener.local_addr()?.port();
    let token = Arc::new(Zeroizing::new(token));
    let code = Arc::new(Mutex::new(Some(Zeroizing::new(code))));
    if let Some(idle) = idle {
        let (state, watch) = (state.clone(), watch.clone());
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(250));
            if watch.idle_for() >= idle {
                let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                // Dropping wipes every secret (Zeroizing).
                for b in &mut st.brains {
                    b.secret = Secret::Key(Zeroizing::new([0u8; 32]));
                }
                println!(
                    "stopping: no request for {}s (--idle-timeout)",
                    idle.as_secs()
                );
                let _ = std::io::Write::flush(&mut std::io::stdout());
                std::process::exit(0);
            }
        });
    }
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let (token, code, state, watch) =
            (token.clone(), code.clone(), state.clone(), watch.clone());
        std::thread::spawn(move || {
            let _ = handle(stream, &token, &code, port, &state, &watch);
        });
    }
    Ok(())
}

struct Request {
    method: String,
    path: String,
    query: BTreeMap<String, String>,
    host: Option<String>,
    /// How many `Host` headers the request carried (only one is served).
    hosts: usize,
    content_type: Option<String>,
    content_length: Option<usize>,
    content_lengths: usize,
    origin: Option<String>,
    origins: usize,
    sec_fetch_site: Option<String>,
    x_mnemo_token: Option<String>,
}

fn percent_decode(s: &str) -> String {
    fn hex(c: u8) -> Option<u8> {
        (c as char).to_digit(16).map(|d| d as u8)
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse(head: &str) -> Option<Request> {
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let target = first.next()?;
    first.next()?.strip_prefix("HTTP/1.")?;
    let (path, qs) = target.split_once('?').unwrap_or((target, ""));
    let mut query = BTreeMap::new();
    for pair in qs.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        query.insert(percent_decode(k), percent_decode(v));
    }
    let mut host = None;
    let mut hosts = 0;
    let mut content_type = None;
    let mut content_length = None;
    let mut content_lengths = 0;
    let mut origin = None;
    let mut origins = 0;
    let mut sec_fetch_site = None;
    let mut x_mnemo_token = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("host") {
                hosts += 1;
                host = Some(val.to_ascii_lowercase());
            } else if key.eq_ignore_ascii_case("content-type") {
                content_type = Some(val.to_string());
            } else if key.eq_ignore_ascii_case("content-length") {
                content_lengths += 1;
                content_length = val.parse::<usize>().ok();
            } else if key.eq_ignore_ascii_case("origin") {
                origins += 1;
                origin = Some(val.to_ascii_lowercase());
            } else if key.eq_ignore_ascii_case("sec-fetch-site") {
                sec_fetch_site = Some(val.to_ascii_lowercase());
            } else if key.eq_ignore_ascii_case("x-mnemo-token") {
                x_mnemo_token = Some(val.to_string());
            }
        }
    }
    Some(Request {
        method,
        path: path.to_string(),
        query,
        host,
        hosts,
        content_type,
        content_length,
        content_lengths,
        origin,
        origins,
        sec_fetch_site,
        x_mnemo_token,
    })
}

/// Equal-time comparison, so the token can't be guessed byte by byte.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn respond(
    s: &mut TcpStream,
    status: &str,
    ctype: &str,
    body: &[u8],
    extra: &str,
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\n{extra}Connection: close\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes())?;
    s.write_all(body)?;
    s.flush()
}

fn respond_json(s: &mut TcpStream, status: &str, v: &Value) -> std::io::Result<()> {
    respond(
        s,
        status,
        "application/json; charset=utf-8",
        v.to_string().as_bytes(),
        "",
    )
}

fn handle(
    mut s: TcpStream,
    token: &str,
    code: &Mutex<Option<Zeroizing<String>>>,
    port: u16,
    state: &Mutex<State>,
    watch: &Watch,
) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    s.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = s.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > MAX_HEAD {
            return respond(
                &mut s,
                "431 Request Header Fields Too Large",
                "text/plain",
                b"too large",
                "",
            );
        }
    }
    let end = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(buf.len());
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let Some(req) = parse(&head) else {
        return respond(&mut s, "400 Bad Request", "text/plain", b"bad request", "");
    };
    // DNS rebinding: a page on another site that resolves its name to
    // 127.0.0.1 still sends its own name as the Host.
    // Exactly one Host: with several, which one counts would be up to
    // whoever reads them.
    if req.hosts != 1 {
        return respond(
            &mut s,
            "400 Bad Request",
            "text/plain",
            b"exactly one Host header",
            "",
        );
    }
    let ok_host = req
        .host
        .as_deref()
        .is_some_and(|h| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}"));
    if !ok_host {
        return respond(&mut s, "403 Forbidden", "text/plain", b"wrong Host", "");
    }
    if req.method == "POST" && req.path == "/api/confirm" {
        let initial_body = if end + 4 <= buf.len() {
            &buf[end + 4..]
        } else {
            &[]
        };
        return handle_confirm(&mut s, &req, initial_body, token, port, state, watch);
    }
    if req.method != "GET" {
        return respond(
            &mut s,
            "405 Method Not Allowed",
            "text/plain",
            b"only GET is served (and POST /api/confirm)",
            "Allow: GET\r\n",
        );
    }
    // The page holds no data, so it's served without a code or the token: a
    // refresh still loads, and it then reads the token its tab kept. Every
    // API route below needs the token.
    if req.path == "/" {
        return respond(
            &mut s,
            "200 OK",
            "text/html; charset=utf-8",
            PAGE.as_bytes(),
            "Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; \
             style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; \
             form-action 'none'; frame-ancestors 'none'\r\n",
        );
    }
    // The printed link's one-time code, exchanged once for the token. After
    // that the code opens nothing, so a copy of the link (the browser's
    // history, the `--open` page) is dead.
    if req.path == "/api/session" {
        let mut slot = code.lock().unwrap_or_else(|p| p.into_inner());
        let ok = req
            .query
            .get("c")
            .is_some_and(|c| slot.as_deref().is_some_and(|k| same(c, k)));
        if !ok {
            return respond(
                &mut s,
                "403 Forbidden",
                "text/plain",
                b"this link has been used, or is wrong",
                "",
            );
        }
        *slot = None;
        drop(slot);
        // The browser that exchanged the code is the one that loaded the
        // page (`--open` removes its forwarding page once this is set).
        watch.page_served.store(true, Ordering::Relaxed);
        watch.touch();
        return respond_json(&mut s, "200 OK", &json!({ "token": token }));
    }
    if !req.query.get("t").is_some_and(|t| same(t, token)) {
        return respond(
            &mut s,
            "403 Forbidden",
            "text/plain",
            b"missing or wrong token",
            "",
        );
    }
    watch.touch();
    // RB-003.7: build the response under the lock, then release it before
    // writing to the client, so a slow reader doesn't hold up other
    // requests.
    let (status, body) = {
        let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
        let confirm_enabled = st.confirm_enabled;
        let brains_meta = st.brains_meta();
        let entry = st.primary_mut();
        if req.path == "/api/reload" {
            let if_changed = req.query.get("if_changed").map(String::as_str) == Some("1");
            let current_stamp = Mnemo::file_stamp(Path::new(&entry.path));
            if if_changed && current_stamp.is_some() && current_stamp == entry.loaded.file_stamp {
                // File unchanged: skip redundant KDF, refresh live waiter sidecars in place.
                entry
                    .loaded
                    .coordination
                    .refresh_waiters(Path::new(&entry.path), now());
                let mut v = about(&entry.loaded, &entry.id, &brains_meta, confirm_enabled);
                v["reloaded"] = json!(false);
                v["waiters_refreshed"] = json!(true);
                ("200 OK", v)
            } else {
                match load(&entry.path, &entry.secret) {
                    Ok(l) => {
                        entry.loaded = l;
                        let mut v = about(&entry.loaded, &entry.id, &brains_meta, confirm_enabled);
                        v["reloaded"] = json!(true);
                        ("200 OK", v)
                    }
                    // The previous load stays, so the views keep working.
                    Err(e) => ("409 Conflict", json!({ "error": e, "brain": entry.id })),
                }
            }
        } else {
            // Refresh live hook.wait.* sidecars before serving live coordination routes.
            if matches!(
                req.path.as_str(),
                "/api/presence" | "/api/coordination" | "/api/overview"
            ) {
                entry
                    .loaded
                    .coordination
                    .refresh_waiters(Path::new(&entry.path), now());
            }
            match route(
                &entry.loaded,
                &entry.id,
                &brains_meta,
                confirm_enabled,
                &req,
            ) {
                Ok(Some(v)) => ("200 OK", v),
                Ok(None) => (
                    "404 Not Found",
                    json!({ "error": "not found", "brain": entry.id }),
                ),
                // v0.19.0: a malformed parameter (a date) is the caller's.
                Err(e) => ("400 Bad Request", json!({ "error": e, "brain": entry.id })),
            }
        }
    };
    respond_json(&mut s, status, &body)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmBody {
    id: String,
}

fn is_valid_json_content_type(ct: Option<&str>) -> bool {
    let Some(raw) = ct else { return false };
    let mut parts = raw.split(';').map(str::trim);
    let Some(media) = parts.next() else {
        return false;
    };
    if !media.eq_ignore_ascii_case("application/json") {
        return false;
    }
    for param in parts {
        if param.is_empty() {
            continue;
        }
        let Some((k, v)) = param.split_once('=') else {
            return false;
        };
        let v_clean = v.trim().trim_matches('"');
        if !k.trim().eq_ignore_ascii_case("charset") || !v_clean.eq_ignore_ascii_case("utf-8") {
            return false;
        }
    }
    true
}

/// v0.26.0 (`REV-031.1`): 5-layer CSRF-defended 1-click confirmation endpoint.
///
/// Layer 1 (Host) is already verified by `handle()`.
/// Layer 2: strict `Content-Type: application/json` (zero CORS headers).
/// Layer 3: exact `Origin` matching loopback `http://<host>` AND
///          `Sec-Fetch-Site: same-origin`.
/// Layer 4: constant-time `X-Mnemo-Token` header (NEVER accepts `?t=` on POST).
/// Layer 5: bounded <= 4 KiB body accepting ONLY `{"id": "<ulid>"}`, refusing
///          tombstones, superseded records, and non-fact system kinds (409/403).
fn handle_confirm(
    s: &mut TcpStream,
    req: &Request,
    initial_body: &[u8],
    token: &str,
    port: u16,
    state: &Mutex<State>,
    watch: &Watch,
) -> std::io::Result<()> {
    // Layer 2: strict Content-Type: application/json (zero CORS headers).
    if !is_valid_json_content_type(req.content_type.as_deref()) {
        return respond_json(
            s,
            "415 Unsupported Media Type",
            &json!({ "error": "Content-Type must be application/json" }),
        );
    }

    // Layer 3: exact Origin match AND Sec-Fetch-Site: same-origin.
    let expected_origin = req
        .host
        .as_deref()
        .map(|h| format!("http://{h}"))
        .unwrap_or_default();
    let ok_origin = req.origins == 1
        && req.origin.as_deref().is_some_and(|o| {
            o == expected_origin
                && (o == format!("http://127.0.0.1:{port}")
                    || o == format!("http://localhost:{port}"))
        });
    if !ok_origin {
        return respond_json(
            s,
            "403 Forbidden",
            &json!({ "error": "Origin header missing or not matching loopback host" }),
        );
    }
    if req.sec_fetch_site.as_deref() != Some("same-origin") {
        return respond_json(
            s,
            "403 Forbidden",
            &json!({ "error": "Sec-Fetch-Site must be same-origin" }),
        );
    }

    // Layer 4: constant-time X-Mnemo-Token header; NEVER accept ?t= on POST.
    if req.query.contains_key("t") {
        return respond_json(
            s,
            "403 Forbidden",
            &json!({ "error": "query token ?t= is not accepted on POST; send X-Mnemo-Token header" }),
        );
    }
    if !req.x_mnemo_token.as_deref().is_some_and(|t| same(t, token)) {
        return respond_json(
            s,
            "403 Forbidden",
            &json!({ "error": "missing or wrong X-Mnemo-Token header" }),
        );
    }

    // Layer 5: bounded <= 4 KiB body accepting ONLY {"id": "<ulid>"}.
    if req.content_lengths != 1 {
        return respond_json(
            s,
            "411 Length Required",
            &json!({ "error": "POST /api/confirm requires a single Content-Length header" }),
        );
    }
    let Some(cl) = req.content_length else {
        return respond_json(
            s,
            "400 Bad Request",
            &json!({ "error": "invalid Content-Length header" }),
        );
    };
    if cl == 0 {
        return respond_json(
            s,
            "400 Bad Request",
            &json!({ "error": "empty body; expected {\"id\": \"<ulid>\"}" }),
        );
    }
    if cl > MAX_CONFIRM_BODY || initial_body.len() > MAX_CONFIRM_BODY {
        return respond_json(
            s,
            "413 Payload Too Large",
            &json!({ "error": "body exceeds 4 KiB limit" }),
        );
    }
    let mut body = Vec::with_capacity(cl);
    let take_init = initial_body.len().min(cl);
    body.extend_from_slice(&initial_body[..take_init]);
    while body.len() < cl {
        let mut chunk = [0u8; 1024];
        let want = (cl - body.len()).min(chunk.len());
        let n = s.read(&mut chunk[..want])?;
        if n == 0 {
            return respond_json(
                s,
                "400 Bad Request",
                &json!({ "error": "truncated request body" }),
            );
        }
        body.extend_from_slice(&chunk[..n]);
    }

    let parsed: ConfirmBody = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(e) => {
            return respond_json(
                s,
                "400 Bad Request",
                &json!({ "error": format!("invalid JSON body (only {{\"id\": \"<ulid>\"}} allowed): {e}") }),
            );
        }
    };
    let ulid_str = parsed.id.trim();
    if Ulid::from_string(ulid_str).is_err() {
        return respond_json(
            s,
            "400 Bad Request",
            &json!({ "error": format!("invalid ULID '{ulid_str}'") }),
        );
    }

    watch.touch();

    // Check read-only mode and clone target path + secret outside the write window
    // so concurrent read routes are never blocked on SharedMnemo I/O.
    let (path, secret_copy) = {
        let st = state.lock().unwrap_or_else(|p| p.into_inner());
        if !st.confirm_enabled {
            return respond_json(
                s,
                "403 Forbidden",
                &json!({ "error": "confirm disabled: inspector is in read-only mode" }),
            );
        }
        let entry = &st.brains[0];
        let sec = match &entry.secret {
            Secret::Passphrase(p) => Secret::Passphrase(p.clone()),
            Secret::Key(k) => Secret::Key(k.clone()),
        };
        (entry.path.clone(), sec)
    };

    // Acquire SharedMnemo::write ONLY for this single-record confirm click.
    let shared_opts = crate::wait_opts();
    let opened = match &secret_copy {
        Secret::Passphrase(p) => Mnemo::open_shared(&path, p, shared_opts),
        Secret::Key(k) => Mnemo::open_shared_with_key(&path, k, shared_opts),
    };
    let mut shared = match opened {
        Ok(h) => h,
        Err(MnemoError::ReadOnly) => {
            return respond_json(
                s,
                "403 Forbidden",
                &json!({ "error": "brain file is read-only" }),
            );
        }
        Err(e) => {
            return respond_json(s, "409 Conflict", &json!({ "error": open_error(e) }));
        }
    };

    let updated = match shared.confirm_memory(ulid_str, ConfirmOpts::via("inspect").by("inspect")) {
        Ok(m) => m,
        Err(MnemoError::ReadOnly) => {
            return respond_json(
                s,
                "403 Forbidden",
                &json!({ "error": "brain file is read-only" }),
            );
        }
        Err(MnemoError::Invalid(msg) | MnemoError::NotFound(msg)) => {
            return respond_json(s, "409 Conflict", &json!({ "error": msg }));
        }
        Err(e) => {
            return respond_json(s, "409 Conflict", &json!({ "error": e.to_string() }));
        }
    };
    drop(shared);

    // Refresh in-memory snapshot so subsequent GETs reflect the confirmed fact.
    let (epistemic_counts, brain_id, mem_json) = {
        let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
        let entry = st.primary_mut();
        if let Ok(reloaded) = load(&entry.path, &entry.secret) {
            entry.loaded = reloaded;
        }
        let id_str = updated.id.to_string();
        let mem = entry
            .loaded
            .memories
            .iter()
            .find(|m| m.get("id").and_then(Value::as_str) == Some(id_str.as_str()))
            .cloned()
            .unwrap_or_else(|| memory_json(&updated, now(), &[]));
        (
            entry
                .loaded
                .overview
                .get("epistemic")
                .cloned()
                .unwrap_or(Value::Null),
            entry.id.clone(),
            mem,
        )
    };

    respond_json(
        s,
        "200 OK",
        &json!({
            "confirmed": true,
            "brain": brain_id,
            "memory": mem_json,
            "epistemic": epistemic_counts,
        }),
    )
}

fn with_brain(mut v: Value, brain_id: &str) -> Value {
    match &mut v {
        Value::Object(map) => {
            map.insert("brain".into(), json!(brain_id));
        }
        Value::Array(arr) => {
            for item in arr {
                if let Value::Object(map) = item {
                    map.insert("brain".into(), json!(brain_id));
                }
            }
        }
        _ => {}
    }
    v
}

fn about(l: &Loaded, brain_id: &str, brains_meta: &Value, confirm_enabled: bool) -> Value {
    let mut a = l.about.clone();
    a["brain"] = json!(brain_id);
    a["brains"] = brains_meta.clone();
    a["loaded_at"] = json!(l.loaded_at);
    a["load_ms"] = json!(l.load_ms);
    a["confirm_enabled"] = json!(confirm_enabled);
    a["read_only"] = json!(!confirm_enabled);
    a
}

fn presence_json(l: &Loaded, brain_id: &str) -> Value {
    let snap = &l.coordination;
    let agents: Vec<Value> = snap
        .agents
        .iter()
        .map(|a| {
            let (state_kind, status_label) = agent_status_label(a);
            json!({
                "agent": a.agent,
                "role": a.role,
                "tool": a.tool,
                "last_active": a.last_active,
                "alive": a.alive,
                "claims": a.claims,
                "waiter": a.waiter,
                "cooldown_remaining_secs": a.cooldown_remaining_secs,
                "wakes_in_hour": a.wakes_in_hour,
                "wake_per_hour": a.wake_per_hour,
                "unread_messages": a.unread_messages,
                "active_tasks": a.active_tasks,
                "state_kind": state_kind,
                "status_label": status_label,
            })
        })
        .collect();
    json!({
        "brain": brain_id,
        "captured_at": snap.captured_at,
        "wake_paused": snap.wake_paused,
        "agents": agents,
    })
}

fn coordination_json(l: &Loaded, brain_id: &str) -> Value {
    let mut v = serde_json::to_value(&l.coordination).unwrap_or_else(|_| json!({}));
    if let Some(obj) = v.as_object_mut() {
        // Preserve SnapshotBrainStats under `brain_stats` so top-level `brain`
        // consistently identifies the active brain (`"project"`) on every route.
        if let Some(stats) = obj.remove("brain") {
            obj.insert("brain_stats".into(), stats);
        }
        obj.insert("brain".into(), json!(brain_id));
    }
    if let Some(arr) = v.get_mut("agents").and_then(Value::as_array_mut) {
        for (item, a) in arr.iter_mut().zip(&l.coordination.agents) {
            let (state_kind, status_label) = agent_status_label(a);
            if let Some(obj) = item.as_object_mut() {
                obj.insert("state_kind".into(), json!(state_kind));
                obj.insert("status_label".into(), json!(status_label));
            }
        }
    }
    v
}

/// v0.19.0: the date range a request asks for: `since` and `until`, each a
/// number of unix seconds, inclusive, either left out for open-ended. The
/// page turns the viewer's local From and To dates into these.
fn date_range(req: &Request) -> Result<(Option<i64>, Option<i64>), String> {
    let get = |k: &str| -> Result<Option<i64>, String> {
        match req.query.get(k).map(String::as_str) {
            None | Some("") => Ok(None),
            Some(v) => v
                .parse::<i64>()
                .map(Some)
                .map_err(|_| format!("{k}: {v:?} isn't a time in unix seconds")),
        }
    };
    Ok((get("since")?, get("until")?))
}

/// Whether `t` (unix seconds, or JSON null) is in the range.
fn in_range(t: &Value, (since, until): (Option<i64>, Option<i64>)) -> bool {
    let Some(t) = t.as_i64() else {
        return since.is_none() && until.is_none();
    };
    since.is_none_or(|s| t >= s) && until.is_none_or(|u| t <= u)
}

fn route(
    l: &Loaded,
    brain_id: &str,
    brains_meta: &Value,
    confirm_enabled: bool,
    req: &Request,
) -> Result<Option<Value>, String> {
    let range = date_range(req)?;
    match req.query.get("date").map(String::as_str) {
        None | Some("") | Some("created") | Some("updated") => {}
        Some(v) => return Err(format!("date: {v:?} isn't created or updated")),
    }
    Ok(
        route_in(l, brain_id, brains_meta, confirm_enabled, req, range)
            .map(|v| with_brain(v, brain_id)),
    )
}

fn route_in(
    l: &Loaded,
    brain_id: &str,
    brains_meta: &Value,
    confirm_enabled: bool,
    req: &Request,
    range: (Option<i64>, Option<i64>),
) -> Option<Value> {
    let q = |k: &str| {
        req.query
            .get(k)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    };
    match req.path.as_str() {
        "/api/about" => Some(about(l, brain_id, brains_meta, confirm_enabled)),
        "/api/overview" => Some(l.overview.clone()),
        "/api/size" => Some(l.size.clone()),
        "/api/presence" => Some(presence_json(l, brain_id)),
        "/api/coordination" => Some(coordination_json(l, brain_id)),
        "/api/messages" => {
            let dated: Vec<Value> = l
                .messages
                .iter()
                .filter(|m| in_range(&m["created_at"], range))
                .cloned()
                .collect();
            let list: Vec<Value> = dated
                .iter()
                .filter(|m| {
                    q("agent").is_none_or(|a| m["from"] == a || m["to"] == a)
                        && q("state").is_none_or(|s| m["status"] == s || m["delivery"] == s)
                })
                .cloned()
                .collect();
            let unread = dated
                .iter()
                .filter(|m| m["status"].as_str() == Some("unread"))
                .count();
            Some(json!({
                "total": dated.len(),
                "unread": unread,
                "agents": l.message_agents,
                "states": ["unread", "acked", "sent", "delivered", "seen", "done"],
                "messages": list,
            }))
        }
        "/api/memories" => {
            let order: Vec<(usize, Option<f32>)> = match q("q") {
                Some(text) => l
                    .contents
                    .search(text, l.memories.len())
                    .into_iter()
                    .map(|(i, s)| (i, Some(s)))
                    .collect(),
                None => (0..l.memories.len()).map(|i| (i, None)).collect(),
            };
            let types: Option<Vec<&str>> = q("type").map(|t| t.split(',').collect());
            let keep = |m: &Value| {
                in_range(&m["created_at"], range)
                    && types
                        .as_ref()
                        .is_none_or(|ts| ts.contains(&m["type"].as_str().unwrap_or("")))
                    && q("agent").is_none_or(|a| m["agent"] == a)
                    && q("thread").is_none_or(|t| m["thread"] == t)
                    && match q("keyed") {
                        Some("yes") => m.get("key").is_some(),
                        Some("no") => m.get("key").is_none(),
                        _ => true,
                    }
                    && (q("conflict") != Some("yes") || m.get("conflict").is_some())
                    && match q("epistemic") {
                        Some("needs_confirm") => matches!(
                            m.get("epistemic").and_then(Value::as_str),
                            Some("unconfirmed" | "hypothesis")
                        ),
                        Some(want) => m.get("epistemic").and_then(Value::as_str) == Some(want),
                        None => true,
                    }
            };
            // RB-003.7: count the matches, then clone only the page.
            let matches: Vec<(usize, Option<f32>)> = order
                .into_iter()
                .filter(|(i, _)| keep(&l.memories[*i]))
                .collect();
            let limit: usize = q("limit")
                .and_then(|v| v.parse().ok())
                .unwrap_or(200)
                .min(MAX_PAGE);
            let offset: usize = q("offset").and_then(|v| v.parse().ok()).unwrap_or(0);
            let total = matches.len();
            let page: Vec<Value> = matches
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|(i, score)| {
                    let mut m = l.memories[i].clone();
                    if let Some(s) = score {
                        m["score"] = json!(s);
                    }
                    m
                })
                .collect();
            let agents = &l.agents;
            Some(json!({ "total": total, "offset": offset, "memories": page, "agents": agents }))
        }
        "/api/keys" => Some(Value::Array(
            l.keys
                .iter()
                .map(|((key, owner), vs)| {
                    json!({
                        "key": key,
                        "owner": owner,
                        "versions": vs.len(),
                        "current": vs.last().map(|v| v.content.as_str()),
                        "updated_at": vs.last().map(|v| v.created_at),
                    })
                })
                .collect(),
        )),
        "/api/history" => {
            let key = q("key")?;
            let owner = req.query.get("owner").cloned().unwrap_or_default();
            let vs = l.keys.get(&(key.to_string(), owner.clone()))?;
            Some(json!({
                "key": key,
                "owner": owner,
                "versions": vs.iter().map(|v| json!({
                    "id": v.id,
                    "content": v.content,
                    "created_at": v.created_at,
                    "invalid_at": v.invalid_at,
                    "current": v.invalid_at.is_none(),
                    "epistemic": v.epistemic,
                    "epistemic_badge": v.epistemic_badge,
                    "can_confirm": v.can_confirm,
                })).collect::<Vec<_>>(),
            }))
        }
        "/api/threads" => Some(json!({
            "project_essence": l.project_essence,
            "threads": l.threads.iter().map(|t| json!({
                "id": t.id,
                "turns": t.turns.len(),
                "essence_items": t.essence_items,
            })).collect::<Vec<_>>(),
        })),
        "/api/thread" => {
            let id = q("id")?;
            let t = l.threads.iter().find(|t| t.id == id)?;
            let mut v = json!({
                "id": t.id,
                "essence": t.essence,
                "essence_items": t.essence_items,
                "turn_count": t.turns.len(),
            });
            // The archive only on demand: it can be long.
            if q("turns") == Some("1") {
                v["turns"] = Value::Array(t.turns.clone());
            }
            Some(v)
        }
        "/api/snapshots" => Some(l.snapshots.clone()),
        // v0.18.1 (INSPECT-COORD): the counts are over every finding (or
        // task); the list is the filtered one.
        "/api/findings" => {
            // v0.19.0: the date range narrows the counts and the total too;
            // the other filters narrow only the list.
            let dated: Vec<Value> = l
                .findings
                .iter()
                .filter(|f| in_range(&f["created_at"], range))
                .cloned()
                .collect();
            let list: Vec<Value> = dated
                .iter()
                .filter(|f| {
                    ["status", "category", "priority"]
                        .iter()
                        .all(|k| q(k).is_none_or(|want| f[*k] == want))
                })
                .cloned()
                .collect();
            Some(json!({
                "total": dated.len(),
                "counts": status_counts(&dated, &FINDING_STATUS_ORDER),
                "findings": list,
                // The filters' choices, from the engine's own lists.
                "statuses": FINDING_STATUS_ORDER,
                "categories": mnemo_engine::FINDING_CATEGORIES,
                "priorities": mnemo_engine::FINDING_PRIORITIES,
            }))
        }
        "/api/tasks" => {
            // v0.19.0: by when a task was added (`date=created`, the
            // default) or last changed (`date=updated`).
            let field = if q("date") == Some("updated") {
                "updated_at"
            } else {
                "created_at"
            };
            let dated: Vec<Value> = l
                .tasks
                .iter()
                .filter(|t| in_range(&t[field], range))
                .cloned()
                .collect();
            let list: Vec<Value> = dated
                .iter()
                .filter(|t| q("status").is_none_or(|want| t["status"] == want))
                .cloned()
                .collect();
            Some(json!({
                "total": dated.len(),
                "counts": status_counts(&dated, &TASK_STATUS_ORDER),
                "tasks": list,
                "statuses": TASK_STATUS_ORDER,
            }))
        }
        _ => None,
    }
}

/// Write a page that redirects to `url` into a new private directory
/// (0700, the file 0600, on Unix), so the URL never goes on a command line.
/// Returns the directory and the page's path.
pub fn write_redirect(url: &str) -> std::io::Result<(std::path::PathBuf, std::path::PathBuf)> {
    let tag: String = Mnemo::generate_key()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dir = std::env::temp_dir().join(format!("mnemo-inspect-{}-{tag}", std::process::id()));
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut b = std::fs::DirBuilder::new();
        b.mode(0o700);
        b
    };
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    builder.create(&dir)?;
    let page = dir.join("open.html");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&page)?;
    // The URL is ours: digits, hex and fixed characters, nothing to escape.
    write!(
        f,
        "<!doctype html><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\">\
         <meta http-equiv=\"refresh\" content=\"0;url={url}\"><title>mnemo inspect</title>\
         <a href=\"{url}\">Open the inspector</a>"
    )?;
    f.sync_all()?;
    Ok((dir, page))
}

/// Open the inspector in the default browser. The launcher gets the path of
/// a private redirect page, not the URL: a launcher's arguments are visible
/// to other users of the machine. The page is deleted once the browser has
/// loaded the inspector, or after a minute.
pub fn open_browser(url: &str, watch: Arc<Watch>) -> std::io::Result<()> {
    let (dir, page) = write_redirect(url)?;
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut cmd = std::process::Command::new("xdg-open");
    let launched = cmd
        .arg(&page)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ());
    std::thread::spawn(move || {
        let start = Instant::now();
        while !watch.page_served.load(Ordering::Relaxed)
            && start.elapsed() < Duration::from_secs(60)
        {
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = std::fs::remove_dir_all(&dir);
    });
    launched
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_parse_and_decode() {
        let r =
            parse("GET /api/memories?q=oat+milk&key=a%3Ab&t=x HTTP/1.1\r\nHost: 127.0.0.1:9\r\n")
                .unwrap();
        assert_eq!(
            (r.method.as_str(), r.path.as_str()),
            ("GET", "/api/memories")
        );
        assert_eq!(r.query["q"], "oat milk");
        assert_eq!(r.query["key"], "a:b");
        assert_eq!(r.host.as_deref(), Some("127.0.0.1:9"));
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert!(parse("garbage").is_none());
    }

    #[test]
    fn tokens_compare_in_full() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd") && !same("abc", "ab"));
        assert_eq!(new_token().len(), 64);
        assert_ne!(new_token(), new_token());
    }

    #[test]
    fn chains_follow_the_links_not_the_ids() {
        let v = |id: &str, next: Option<&str>, at: i64| Version {
            id: id.into(),
            content: id.into(),
            created_at: at,
            invalid_at: next.map(|_| at),
            superseded_by: next.map(str::to_string),
            epistemic: "unconfirmed".into(),
            epistemic_badge: "[Unconfirmed]".into(),
            can_confirm: next.is_none(),
        };
        // Same second, ids in the wrong order: z -> a -> m.
        let order: Vec<String> = chain_order(vec![
            v("m", None, 5),
            v("a", Some("m"), 5),
            v("z", Some("a"), 5),
        ])
        .into_iter()
        .map(|x| x.id)
        .collect();
        assert_eq!(order, ["z", "a", "m"]);
    }

    #[test]
    fn the_redirect_page_is_private_and_points_at_the_url() {
        let url = "http://127.0.0.1:9/?c=abc123";
        let (dir, page) = write_redirect(url).unwrap();
        let body = std::fs::read_to_string(&page).unwrap();
        assert!(
            body.contains("content=\"0;url=http://127.0.0.1:9/?c=abc123\""),
            "{body}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode =
                |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&page), 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn idle_timeouts_parse() {
        assert_eq!(parse_idle("30m").unwrap(), Some(Duration::from_secs(1800)));
        assert_eq!(parse_idle("90s").unwrap(), Some(Duration::from_secs(90)));
        assert_eq!(parse_idle("1h").unwrap(), Some(Duration::from_secs(3600)));
        assert_eq!(parse_idle("45").unwrap(), Some(Duration::from_secs(2700)));
        assert_eq!(parse_idle("0").unwrap(), None);
        assert!(parse_idle("soon").is_err() && parse_idle("5d").is_err());
        // RB-004.5 item 3: an overflow is refused, not wrapped to "never".
        let too_long = parse_idle("1152921504606846976h").unwrap_err();
        assert!(too_long.contains("too long"), "{too_long}");
        assert!(parse_idle(&format!("{}m", u64::MAX / 60 + 1)).is_err());
        assert!(parse_idle(&format!("{}s", u64::MAX)).unwrap().is_some());
    }

    #[test]
    fn it_binds_loopback_only() {
        let l = bind(None).unwrap();
        assert!(l.local_addr().unwrap().ip().is_loopback());
    }
}
