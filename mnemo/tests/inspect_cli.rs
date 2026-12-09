//! `mnemo inspect` (v0.13, INSP-1 step 5): the read-only inspector.
//!
//! These run the real binary and talk to it over raw HTTP: it binds
//! loopback only; a wrong token, a wrong `Host` and any method but `GET`
//! are refused; the file is byte-identical after a session (reload
//! included) and nothing else is written; a file a writer holds gives the
//! clear message; each view's JSON is right. The acceptance test reads a
//! passphrase export made through the iOS sample's code path
//! (`tests/fixtures/inspect/ios_export.mnemo`, written by the uniffi test
//! `write_the_inspect_fixture`).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use mnemo_engine::{
    Embedder, EmbedderIdentity, EssenceScope, EssenceSection, KdfParams, Memory, MemoryPatch,
    MemoryType, MergeOptions, MergeSecret, Mnemo, MnemoConfig, Scope, ThreadTurn,
};
use serde_json::Value;

const PW: &str = "inspect-pw";

/// A running `mnemo inspect`, killed on drop. `token` is what the printed
/// link's one-time `code` was exchanged for (empty until then).
struct Inspector {
    child: Child,
    port: u16,
    code: String,
    token: String,
}

impl Drop for Inspector {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn(path: &Path, pp: &str, env: &[(&str, &Path)]) -> Inspector {
    spawn_with(path, pp, env, &[])
}

fn spawn_with(path: &Path, pp: &str, env: &[(&str, &Path)], extra: &[&str]) -> Inspector {
    let mut ins = spawn_unexchanged(path, pp, env, extra);
    let (status, body) = request(
        ins.port,
        "GET",
        &format!("/api/session?c={}", ins.code),
        &ins.host(),
    );
    assert_eq!(status, 200, "exchanging the link's code: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    ins.token = v["token"].as_str().unwrap().to_string();
    ins
}

/// A running inspector whose printed link hasn't been used yet.
fn spawn_unexchanged(path: &Path, pp: &str, env: &[(&str, &Path)], extra: &[&str]) -> Inspector {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mnemo"));
    cmd.args(["inspect", path.to_str().unwrap()])
        .args(extra)
        .env("MNEMO_PASSPHRASE", pp)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("run mnemo inspect");
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let url = loop {
        match lines.next() {
            Some(Ok(l)) if l.starts_with("http://") => break l,
            Some(Ok(_)) => continue,
            _ => {
                let mut err = String::new();
                child
                    .stderr
                    .take()
                    .unwrap()
                    .read_to_string(&mut err)
                    .unwrap();
                panic!("inspect exited before printing its URL: {err}");
            }
        }
    };
    // Keep draining stdout so the child never blocks on a full pipe.
    std::thread::spawn(move || for _ in lines {});
    let rest = url
        .strip_prefix("http://127.0.0.1:")
        .expect("a loopback URL");
    let (port, code) = rest
        .split_once("/?c=")
        .expect("a link with a one-time code");
    Inspector {
        child,
        port: port.parse().unwrap(),
        code: code.to_string(),
        token: String::new(),
    }
}

/// One raw request; returns (status, body).
fn request(port: u16, method: &str, target: &str, host: &str) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        s,
        "{method} {target} HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let status = out[9..12].parse().unwrap();
    let body = out
        .split_once("\r\n\r\n")
        .map(|x| x.1)
        .unwrap_or("")
        .to_string();
    (status, body)
}

impl Inspector {
    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }
    fn get(&self, path: &str, query: &str) -> (u16, String) {
        let sep = if query.is_empty() { "" } else { "&" };
        request(
            self.port,
            "GET",
            &format!("{path}?t={}{sep}{query}", self.token),
            &self.host(),
        )
    }
    fn json(&self, path: &str, query: &str) -> Value {
        let (status, body) = self.get(path, query);
        assert_eq!(status, 200, "{path}?{query}: {body}");
        serde_json::from_str(&body).unwrap()
    }
}

struct Words;
impl Embedder for Words {
    fn identity(&self) -> EmbedderIdentity {
        EmbedderIdentity {
            name: "inspect-test-words".into(),
            dimensions: 4,
            normalize: false,
            ..Default::default()
        }
    }
    fn embed(&self, texts: &[&str]) -> mnemo_engine::Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|t| vec![t.len() as f32 + 1.0, 1.0, 0.5, 0.25])
            .collect())
    }
}

/// Memories over two agents, a keyed fact with three versions, a thread
/// with turns and essence, project essence, and a few flushes (snapshots).
fn fixture(dir: &Path) -> PathBuf {
    let path = dir.join("i.mnemo");
    let cfg = MnemoConfig {
        dimensions: 4,
        kdf: KdfParams::fast(),
        ..Default::default()
    };
    let mut db = Mnemo::create(&path, PW, cfg).unwrap();
    db.set_embedder(Words).unwrap();
    let v = |i: f32| vec![i + 1.0, 0.5, 0.25, 1.0];
    db.remember(
        Memory::new("Deploys go out on Tuesdays", MemoryType::Procedural, v(0.0)).with_agent("ops"),
    )
    .unwrap();
    db.remember(
        Memory::new("The user likes oat milk", MemoryType::Semantic, v(1.0))
            .with_agent("assistant")
            .with_scope(Scope::Shared),
    )
    .unwrap();
    db.flush().unwrap();
    for (i, region) in ["eu-west-1", "eu-central-1", "us-east-2"]
        .iter()
        .enumerate()
    {
        db.remember_keyed(
            Memory::new(
                format!("region: {region}"),
                MemoryType::Semantic,
                v(2.0 + i as f32),
            )
            .with_agent("ops"),
            "deploy:region",
        )
        .unwrap();
        db.flush().unwrap();
    }
    let turns: Vec<ThreadTurn> = [
        ("user", "Plan the offsite in Lisbon"),
        ("assistant", "Booked for May"),
    ]
    .iter()
    .enumerate()
    .map(|(i, (role, text))| ThreadTurn {
        turn_id: format!("t{i}"),
        role: role.to_string(),
        content: text.to_string(),
        timestamp: Some(1_794_389_400 + i as i64),
    })
    .collect();
    db.ingest_thread("offsite", &turns).unwrap();
    db.essence_add(
        EssenceScope::Thread("offsite".into()),
        EssenceSection::Decisions,
        "The offsite is in Lisbon in May",
        None,
    )
    .unwrap();
    db.essence_add(
        EssenceScope::Project,
        EssenceSection::Conventions,
        "Every change goes through a PR",
        None,
    )
    .unwrap();
    db.close().unwrap();
    path
}

/// The printed link carries a one-time code, not the token. The page
/// exchanges it once for the token; after that the code opens nothing, so a
/// copy in the browser's history or `--open`'s forwarding page is dead.
#[test]
fn the_printed_link_works_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path());
    let mut ins = spawn_unexchanged(&path, PW, &[], &[]);
    let host = ins.host();
    let session = |q: &str| request(ins.port, "GET", &format!("/api/session{q}"), &host);
    assert_eq!(ins.code.len(), 64);

    // The code is not the token: it opens no data route.
    let as_token = format!("/api/about?t={}", ins.code);
    assert_eq!(request(ins.port, "GET", &as_token, &host).0, 403);
    // A missing or wrong code is refused and doesn't use up the right one.
    assert_eq!(session("").0, 403);
    assert_eq!(session("?c=nope").0, 403);
    let last = if ins.code.ends_with('0') { '1' } else { '0' };
    assert_eq!(session(&format!("?c={}{last}", &ins.code[..63])).0, 403);
    // Another site's Host can't exchange it either.
    let code_q = format!("/api/session?c={}", ins.code);
    assert_eq!(request(ins.port, "GET", &code_q, "evil.example:80").0, 403);

    // The first use gives the token; the second is refused.
    let (status, body) = session(&format!("?c={}", ins.code));
    assert_eq!(status, 200, "{body}");
    let token = serde_json::from_str::<Value>(&body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(token.len(), 64);
    assert_ne!(token, ins.code);
    let (status, body) = session(&format!("?c={}", ins.code));
    assert_eq!(status, 403, "a second use of the code: {body}");
    assert!(body.contains("used"), "{body}");

    // The token works, and the page (which holds no data) still loads.
    ins.token = token;
    assert!(ins.json("/api/about", "")["path"].is_string());
    assert_eq!(request(ins.port, "GET", "/", &host).0, 200);
}

#[test]
fn it_binds_loopback_and_refuses_wrong_tokens_hosts_and_methods() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path());
    let ins = spawn(&path, PW, &[]);
    let host = ins.host();
    // The page holds no data and loads without the token (so a refresh
    // works once it has left the address bar); every API route needs it.
    assert_eq!(ins.get("/", "").0, 200);
    let (status, page) = request(ins.port, "GET", "/", &host);
    assert_eq!(status, 200);
    assert!(
        page.contains("history.replaceState")
            && page.contains("/api/session")
            && page.contains("The inspector has stopped")
            && !page.contains("Tuesdays")
    );
    assert_eq!(
        request(ins.port, "GET", "/api/about", &host).0,
        403,
        "no token"
    );
    assert_eq!(
        request(ins.port, "GET", "/api/memories", &host).0,
        403,
        "no token"
    );
    assert_eq!(request(ins.port, "GET", "/api/about?t=nope", &host).0, 403);
    let last = if ins.token.ends_with('0') { '1' } else { '0' };
    let wrong = format!("/api/about?t={}{last}", &ins.token[..63]);
    assert_eq!(
        request(ins.port, "GET", &wrong, &host).0,
        403,
        "one digit off"
    );
    // DNS rebinding: the right token but another site's Host.
    let good = format!("/api/about?t={}", ins.token);
    assert_eq!(request(ins.port, "GET", &good, "evil.example:80").0, 403);
    assert_eq!(
        request(
            ins.port,
            "GET",
            &good,
            &format!("evil.example:{}", ins.port)
        )
        .0,
        403
    );
    assert_eq!(
        request(
            ins.port,
            "GET",
            &good,
            &format!("127.0.0.1:{}", ins.port + 1)
        )
        .0,
        403
    );
    assert_eq!(
        request(ins.port, "GET", &good, &format!("localhost:{}", ins.port)).0,
        200
    );
    // Exactly one Host header: a second one, in either order, is refused.
    let raw = |head: &str| -> String {
        let mut s = TcpStream::connect(("127.0.0.1", ins.port)).unwrap();
        write!(s, "{head}\r\nConnection: close\r\n\r\n").unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    };
    for head in [
        format!("GET {good} HTTP/1.1\r\nHost: evil.example\r\nHost: {host}"),
        format!("GET {good} HTTP/1.1\r\nHost: {host}\r\nHost: evil.example"),
        format!("GET {good} HTTP/1.1\r\nHost: {host}\r\nhost: {host}"),
    ] {
        let out = raw(&head);
        assert!(out.starts_with("HTTP/1.1 400"), "{head:?}: {out}");
    }
    assert!(raw(&format!("GET {good} HTTP/1.1\r\nHost: {host}")).starts_with("HTTP/1.1 200"));
    assert!(
        raw(&format!("GET {good} HTTP/1.1")).starts_with("HTTP/1.1 400"),
        "no Host"
    );
    // Only GET.
    for m in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS", "HEAD"] {
        assert_eq!(request(ins.port, m, &good, &host).0, 405, "{m}");
    }
    // No CORS: the response never grants another origin.
    let mut s = TcpStream::connect(("127.0.0.1", ins.port)).unwrap();
    write!(
        s,
        "GET {good} HTTP/1.1\r\nHost: {host}\r\nOrigin: https://evil.example\r\n\r\n"
    )
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    assert!(
        !raw.to_ascii_lowercase().contains("access-control-allow"),
        "{raw}"
    );
    assert!(raw.contains("Cache-Control: no-store"));
    // Not reachable on another interface, when this machine has one.
    if let Some(ip) = non_loopback_ip() {
        assert!(
            TcpStream::connect((ip, ins.port)).is_err(),
            "reachable on {ip}"
        );
    }
}

/// This machine's address on its default route, if it has one (no packet
/// is sent).
fn non_loopback_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

#[test]
fn each_view_serves_the_right_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path());
    let ins = spawn(&path, PW, &[]);

    let about = ins.json("/api/about", "");
    assert_eq!(about["format_version"], 9);
    assert_eq!(about["embedder"]["name"], "inspect-test-words");
    assert_eq!(about["dimensions"], 4);
    assert_eq!(about["threads"], 1);
    assert_eq!(about["keys"], 1);
    assert!(about["recall_mode"].is_string() && about["loaded_at"].is_i64());

    // Memories: turns are left out (they're under Threads).
    let all = ins.json("/api/memories", "");
    let contents: Vec<&str> = all["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert!(contents.contains(&"Deploys go out on Tuesdays"));
    assert!(
        !contents.iter().any(|c| c.contains("Booked for May")),
        "{contents:?}"
    );
    assert_eq!(
        all["agents"].as_array().unwrap().len(),
        3,
        "{}",
        all["agents"]
    );
    // Paging: `total` counts every match; only the page comes back.
    let n = all["total"].as_u64().unwrap();
    let page = ins.json("/api/memories", "limit=2&offset=1");
    assert_eq!(page["total"].as_u64().unwrap(), n);
    assert_eq!(page["memories"].as_array().unwrap().len(), 2);
    assert_eq!(page["memories"][0]["id"], all["memories"][1]["id"]);
    let past = ins.json("/api/memories", &format!("offset={n}"));
    assert!(past["memories"].as_array().unwrap().is_empty());
    assert_eq!(past["total"].as_u64().unwrap(), n);
    let ops = ins.json("/api/memories", "agent=ops");
    assert!(ops["memories"]
        .as_array()
        .unwrap()
        .iter()
        .all(|m| m["agent"] == "ops"));
    assert_eq!(ops["total"], 4, "one procedure and three keyed versions");
    let keyed = ins.json("/api/memories", "keyed=yes");
    assert_eq!(keyed["total"], 3);
    let unkeyed = ins.json("/api/memories", "keyed=no&type=procedural");
    assert_eq!(unkeyed["total"], 1);
    let in_thread = ins.json("/api/memories", "thread=offsite");
    assert!(in_thread["memories"]
        .as_array()
        .unwrap()
        .iter()
        .all(|m| m["thread"] == "offsite" && m["kind"] == "essence"));
    // Keyword search (BM25), best first, with a score.
    let hits = ins.json("/api/memories", "q=oat+milk");
    assert_eq!(hits["memories"][0]["content"], "The user likes oat milk");
    assert!(hits["memories"][0]["score"].as_f64().unwrap() > 0.0);
    let ident = ins.json("/api/memories", "q=eu-central-1");
    assert_eq!(ident["memories"][0]["content"], "region: eu-central-1");
    assert_eq!(ins.json("/api/memories", "q=zebra")["total"], 0);

    // Keyed history: oldest to newest, with when each stopped being current.
    let keys = ins.json("/api/keys", "");
    assert_eq!(keys[0]["key"], "deploy:region");
    assert_eq!(keys[0]["owner"], "ops");
    assert_eq!(keys[0]["versions"], 3);
    assert_eq!(keys[0]["current"], "region: us-east-2");
    let h = ins.json("/api/history", "key=deploy%3Aregion&owner=ops");
    let vs = h["versions"].as_array().unwrap();
    let chain: Vec<&str> = vs.iter().map(|v| v["content"].as_str().unwrap()).collect();
    assert_eq!(
        chain,
        [
            "region: eu-west-1",
            "region: eu-central-1",
            "region: us-east-2"
        ]
    );
    assert!(vs[0]["invalid_at"].is_i64() && vs[1]["invalid_at"].is_i64());
    assert!(vs[2]["invalid_at"].is_null() && vs[2]["current"] == true);
    assert_eq!(ins.get("/api/history", "key=missing").0, 404);

    // Threads: the essence render, and the turns only on demand.
    let threads = ins.json("/api/threads", "");
    assert_eq!(threads["threads"][0]["id"], "offsite");
    assert_eq!(threads["threads"][0]["turns"], 2);
    assert!(threads["project_essence"]
        .as_str()
        .unwrap()
        .contains("Every change goes through a PR"));
    let t = ins.json("/api/thread", "id=offsite");
    assert!(t["essence"].as_str().unwrap().contains("Lisbon in May"));
    assert_eq!(t["turn_count"], 2);
    assert!(t.get("turns").is_none());
    let t = ins.json("/api/thread", "id=offsite&turns=1");
    assert_eq!(t["turns"][1]["content"], "Booked for May");
    assert_eq!(t["turns"][0]["role"], "user");

    // Snapshots: the step 4 fields and the list.
    let s = ins.json("/api/snapshots", "");
    let list = s["list"].as_array().unwrap();
    assert!(list.len() >= 4, "{s}");
    assert_eq!(s["retained"], list.len());
    assert_eq!(s["oldest_restorable_at"], list[0]["created_at"]);
    assert!(s["pinned_bytes"].is_u64());

    assert_eq!(ins.get("/api/nothing", "").0, 404);
    let page = ins.get("/", "").1;
    assert!(page.contains("<title>emnemo inspect</title>"));
}

#[test]
fn the_file_is_unchanged_and_nothing_else_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let path = fixture(&data);
    let before = std::fs::read(&path).unwrap();
    let ins = spawn(
        &path,
        PW,
        &[
            ("HOME", &home),
            ("TMPDIR", &home),
            ("TMP", &home),
            ("TEMP", &home),
        ],
    );
    for (p, q) in [
        ("/", ""),
        ("/api/about", ""),
        ("/api/memories", "q=oat"),
        ("/api/keys", ""),
        ("/api/history", "key=deploy%3Aregion&owner=ops"),
        ("/api/thread", "id=offsite&turns=1"),
        ("/api/snapshots", ""),
        ("/api/reload", ""),
    ] {
        assert_eq!(ins.get(p, q).0, 200, "{p}");
    }
    drop(ins);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the session changed the file"
    );
    let names = |d: &Path| -> Vec<String> {
        std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    };
    assert_eq!(
        names(&data),
        ["i.mnemo"],
        "a file appeared beside the .mnemo"
    );
    assert!(
        names(&home).is_empty(),
        "files appeared in HOME/TMPDIR: {:?}",
        names(&home)
    );
}

#[test]
fn reload_reads_the_file_again_and_a_writer_is_never_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path());
    let ins = spawn(&path, PW, &[]);
    assert_eq!(ins.json("/api/memories", "q=Lisbon")["total"], 1);
    // The inspector holds no lock: a writer opens the file while it runs.
    let mut db = Mnemo::open(&path, PW).unwrap();
    db.remember(Memory::new(
        "A note about Lisbon trams",
        MemoryType::Semantic,
        vec![2.0, 1.0, 0.0, 1.0],
    ))
    .unwrap();
    db.flush().unwrap();
    // While the writer holds it, a reload says so and the old data stays.
    let (status, body) = ins.get("/api/reload", "");
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("a writer has this file open"), "{body}");
    assert_eq!(ins.json("/api/memories", "q=Lisbon")["total"], 1);
    db.close().unwrap();
    // Afterwards it reads the new memory.
    let about = ins.json("/api/reload", "");
    assert!(about["loaded_at"].is_i64());
    assert_eq!(ins.json("/api/memories", "q=Lisbon")["total"], 2);
}

#[test]
fn a_file_a_writer_holds_gives_the_clear_message() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path());
    let _writer = Mnemo::open(&path, PW).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_mnemo"))
        .args(["inspect", path.to_str().unwrap()])
        .env("MNEMO_PASSPHRASE", PW)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("a writer has this file open; close it or try again"),
        "{err}"
    );
}

#[test]
fn a_raw_key_file_unlocks_and_a_v8_file_opens() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v8");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("k.mnemo");
    std::fs::copy(fixtures.join("v8_key.mnemo"), &path).unwrap();
    // 12.3: the fixture is checked out 0644; a copy gets the mode a key file
    // needs.
    let key = dir.path().join("v8_key.key");
    std::fs::copy(fixtures.join("v8_key.key"), &key).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_mnemo"))
        .args(["inspect", path.to_str().unwrap(), "--key-file"])
        .arg(&key)
        .env_remove("MNEMO_PASSPHRASE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = String::new();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    out.read_line(&mut first).unwrap();
    let mut url = String::new();
    out.read_line(&mut url).unwrap();
    let _ = child.kill();
    let _ = child.wait();
    assert!(url.starts_with("http://127.0.0.1:"), "{first}{url}");

    // The passphrase v8 fixture, through the usual path.
    std::fs::copy(
        fixtures.join("v8_passphrase.mnemo"),
        dir.path().join("p.mnemo"),
    )
    .unwrap();
    let ins = spawn(&dir.path().join("p.mnemo"), "v8-fixture-passphrase", &[]);
    let about = ins.json("/api/about", "");
    assert_eq!(about["format_version"], 8);
    // v0.12.3 recorded no identity (EMBED-ID-1 is v0.13); the manifest names it.
    assert!(about["embedder"].is_null());
    assert_eq!(about["manifest_embedder"]["name"], "fixture-embedder-r1");
    assert!(ins.json("/api/thread", "id=offsite")["essence"]
        .as_str()
        .unwrap()
        .contains("Lisbon"));
    assert_eq!(ins.json("/api/snapshots", "")["retained"], 7);
}

/// RB-001.14's acceptance test: a passphrase export made through the iOS
/// sample's code path shows its memories, threads and essence.
#[test]
fn it_shows_an_ios_passphrase_export() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inspect/ios_export.mnemo");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mnemo-notes-export.mnemo");
    std::fs::copy(src, &path).unwrap();
    let ins = spawn(&path, "inspect-fixture-passphrase", &[]);

    let about = ins.json("/api/about", "");
    assert_eq!(about["embedder"]["name"], "demo-word-hash");
    assert_eq!(about["dimensions"], 64);
    let m = ins.json("/api/memories", "type=episodic");
    let notes: Vec<&str> = m["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["content"].as_str().unwrap())
        .collect();
    assert!(
        notes.contains(&"Buy oat milk and coffee beans on the way home"),
        "{notes:?}"
    );
    assert_eq!(notes.len(), 3);
    let h = ins.json("/api/history", "key=fact%3Amilk&owner=default");
    let chain: Vec<&str> = h["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["content"].as_str().unwrap())
        .collect();
    assert_eq!(chain, ["milk: oat", "milk: almond"]);
    let t = ins.json("/api/thread", "id=demo-thread&turns=1");
    assert_eq!(t["turn_count"], 3);
    assert!(t["essence"].as_str().unwrap().contains("Sage green walls"));
    assert!(t["essence"]
        .as_str()
        .unwrap()
        .contains("Paint delivery booked"));
    assert_eq!(
        t["turns"][2]["content"],
        "Book the paint delivery for Friday"
    );
    // The export has no project-scope essence, so there's none to show.
    assert!(ins.json("/api/threads", "")["project_essence"].is_null());
}

/// `--idle-timeout`: requests with the token keep the server up; once none
/// has come in for that long, it stops by itself (exit 0) and says why.
#[test]
fn it_stops_after_the_idle_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path());
    let mut ins = spawn_with(&path, PW, &[], &["--idle-timeout", "2s"]);
    for _ in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(800));
        assert_eq!(ins.get("/api/about", "").0, 200, "a request keeps it up");
    }
    // Requests without the token don't keep it alive.
    let start = std::time::Instant::now();
    let status = loop {
        if let Ok(mut c) = TcpStream::connect(("127.0.0.1", ins.port)) {
            let _ = write!(
                c,
                "GET /api/about?t=nope HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                ins.host()
            );
            let _ = c.read_to_string(&mut String::new());
        }
        if let Some(st) = ins.child.try_wait().unwrap() {
            break st;
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(10),
            "still running"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    assert!(status.success());
    assert!(start.elapsed() >= std::time::Duration::from_millis(1500));
    assert!(std::net::TcpStream::connect(("127.0.0.1", ins.port)).is_err());
}

/// v0.18.1 (INSPECT-COORD): the Findings and Tasks tabs' routes, empty and
/// filled. Findings are ordered by id with every status counted, filtered by
/// status, category and priority, and carry their history; an unverified
/// SECURITY finding is shown, marked private. Brain text, `<script>` and
/// all, comes back as JSON strings, and the page never parses it as HTML.
#[test]
fn findings_and_tasks_tabs_serve_read_only_json() {
    use mnemo_engine::{FindingSpec, TaskSpec};
    let dir = tempfile::tempdir().unwrap();
    // Empty: the fixture has no findings or tasks.
    let empty = fixture(dir.path());
    {
        let ins = spawn(&empty, PW, &[]);
        let f = ins.json("/api/findings", "");
        assert_eq!(
            (f["total"].as_u64(), f["findings"].as_array().map(Vec::len)),
            (Some(0), Some(0))
        );
        assert!(f["counts"].as_array().unwrap().is_empty());
        assert_eq!(f["categories"].as_array().unwrap().len(), 6, "{f}");
        let t = ins.json("/api/tasks", "");
        assert_eq!(
            (t["total"].as_u64(), t["tasks"].as_array().map(Vec::len)),
            (Some(0), Some(0))
        );
        let about = ins.json("/api/about", "");
        assert_eq!(
            (about["findings"].as_u64(), about["tasks"].as_u64()),
            (Some(0), Some(0))
        );
    }

    let evil = "<script>alert(1)</script><img src=x onerror=alert(2)>";
    let path = dir.path().join("coord.mnemo");
    {
        let cfg = MnemoConfig {
            dimensions: 4,
            kdf: KdfParams::fast(),
            ..Default::default()
        };
        let mut db = Mnemo::create(&path, PW, cfg).unwrap();
        db.remember(Memory::new(
            "a fact",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        ))
        .unwrap();
        db.set_author(Some("reviewer-b".into()));
        let add = |db: &mut Mnemo, id: &str, category: &str, priority: &str, title: &str| {
            db.finding_add(&{
                let mut built = FindingSpec::default();
                built.id = id.into();
                built.category = category.into();
                built.priority = priority.into();
                built.title = title.into();
                built.body = format!("body of {id}: {evil}");
                built.refs = vec![format!("ref {evil}")];
                built
            })
            .unwrap();
        };
        add(&mut db, "RB-10.1", "PERF", "LOW", "slow");
        add(&mut db, "RB-9.10", "CORRECTNESS", "MEDIUM", "wrong");
        add(&mut db, "RB-9.2", "SECURITY", "HIGH", evil);
        db.set_author(Some("planner-a".into()));
        db.finding_triage("RB-9.2", "accepted", &format!("fix it {evil}"))
            .unwrap();
        db.finding_triage("RB-9.10", "rejected", "not ours")
            .unwrap();
        db.task_add(&{
            let mut built = TaskSpec::default();
            built.title = format!("first {evil}");
            built.body = evil.into();
            built.role = Some("worker".into());
            built.slug = Some("first".into());
            built.refs = vec![format!("RB-9.2 {evil}")];
            built
        })
        .unwrap();
        db.task_add(&{
            let mut built = TaskSpec::default();
            built.title = "Ship it".into();
            built.after = vec!["first".into()];
            built.slug = Some("ship-it".into());
            built
        })
        .unwrap();
        db.set_author(Some("worker-a".into()));
        let taken = db.task_next(Some("worker")).unwrap().expect("a task");
        assert_eq!(taken.task.slug, "first");
        db.close().unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    let ins = spawn(&path, PW, &[]);

    let f = ins.json("/api/findings", "");
    let ids: Vec<&str> = f["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["RB-9.2", "RB-9.10", "RB-10.1"], "ordered by id");
    assert_eq!(f["total"], 3);
    assert_eq!(
        f["counts"],
        serde_json::json!([
            {"status": "open", "count": 1},
            {"status": "accepted", "count": 1},
            {"status": "rejected", "count": 1},
        ])
    );
    let sec = &f["findings"][0];
    assert_eq!(sec["title"], evil, "brain text comes back as a string");
    assert_eq!(sec["triage"], format!("fix it {evil}"));
    assert_eq!(sec["triaged_by"], "planner-a");
    assert_eq!(sec["author"], "reviewer-b");
    assert_eq!(sec["refs"][0], format!("ref {evil}"));
    assert_eq!(
        sec["private"], true,
        "an unverified SECURITY finding, marked"
    );
    assert_eq!(f["findings"][2]["private"], false);
    assert_eq!(sec["history"][0]["to"], "accepted");
    assert!(sec["updated_at"].as_i64().unwrap() >= sec["created_at"].as_i64().unwrap());
    assert_eq!(sec["record_id"].as_str().unwrap().len(), 26);
    // The filters, alone and together; the counts stay over every finding.
    let only = |q: &str| -> Vec<String> {
        ins.json("/api/findings", q)["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["id"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(only("status=open"), ["RB-10.1"]);
    assert_eq!(only("category=SECURITY"), ["RB-9.2"]);
    assert_eq!(only("priority=MEDIUM&status=rejected"), ["RB-9.10"]);
    assert!(only("category=PRODUCT").is_empty());
    assert_eq!(ins.json("/api/findings", "status=open")["total"], 3);

    let t = ins.json("/api/tasks", "");
    let tasks = t["tasks"].as_array().unwrap();
    assert_eq!(t["total"].as_u64().unwrap() as usize, tasks.len());
    let first = &tasks[0];
    assert_eq!(
        first["title"],
        format!("first {evil}"),
        "as `task list` orders them"
    );
    assert_eq!(first["body"], evil);
    assert_eq!(first["status"], "active");
    assert_eq!(first["owner"], "worker-a");
    assert_eq!(first["role"], "worker");
    assert_eq!(first["creator"], "planner-a");
    assert_eq!(first["history"][0]["to"], "active");
    assert_eq!(first["refs"][0], format!("RB-9.2 {evil}"));
    let ship = &tasks[1];
    assert_eq!(
        (ship["slug"].as_str(), ship["status"].as_str()),
        (Some("ship-it"), Some("queued"))
    );
    assert_eq!(ship["after"], serde_json::json!(["first"]));
    assert_eq!(first["slug"], "first");
    let active = ins.json("/api/tasks", "status=active");
    assert_eq!(active["tasks"].as_array().unwrap().len(), 1);
    assert!(active["counts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["status"] == "queued"));
    let about = ins.json("/api/about", "");
    assert_eq!(about["findings"], 3);

    // The JSON is served as JSON, and the page builds every element from
    // text: no HTML sink anywhere in it.
    let (_, head_and_body) = {
        let mut s = TcpStream::connect(("127.0.0.1", ins.port)).unwrap();
        write!(
            s,
            "GET /api/findings?t={} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            ins.token,
            ins.host()
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        ((), out)
    };
    assert!(
        head_and_body.contains("Content-Type: application/json; charset=utf-8")
            && head_and_body.contains("X-Content-Type-Options: nosniff"),
        "{head_and_body}"
    );
    let page = ins.get("/", "").1;
    assert!(page.contains(r#"data-view="findings""#) && page.contains(r#"data-view="tasks""#));
    // RB-015.2: a `#tab` link opens a tab only for the views' own keys.
    assert!(
        page.contains("Object.hasOwn(views, name)") && !page.contains("if (!views[name])"),
        "selectTab checks own keys"
    );
    for sink in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
    ] {
        assert!(!page.contains(sink), "the page uses {sink}");
    }
    drop(ins);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the file is unchanged"
    );
}

/// v0.19.0: the date range. `since` and `until` (unix seconds, inclusive,
/// either open-ended) narrow memories by when they were made, findings the
/// same, and tasks by when they were added or (`date=updated`) last
/// changed; the totals and counts follow it. A malformed value is a 400.
#[test]
fn the_date_range_filters_every_dated_tab() {
    use mnemo_engine::{FindingSpec, TaskSpec};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dated.mnemo");
    let day = 86_400i64;
    let t0 = 1_700_000_000i64;
    {
        let cfg = MnemoConfig {
            dimensions: 4,
            kdf: KdfParams::fast(),
            ..Default::default()
        };
        let mut db = Mnemo::create(&path, PW, cfg).unwrap();
        for i in 0..3i64 {
            let mut m = Memory::new(
                format!("day {i}"),
                MemoryType::Semantic,
                vec![1.0 + i as f32, 0.5, 0.25, 1.0],
            );
            m.created_at = t0 + i * day;
            m.accessed_at = m.created_at;
            db.remember(m).unwrap();
        }
        db.set_author(Some("reviewer-b".into()));
        db.finding_add(&FindingSpec::new("DEMO-1.1", "PERF", "LOW", "slow"))
            .unwrap();
        db.set_author(Some("planner-a".into()));
        db.task_add(&TaskSpec::new("Ship it")).unwrap();
        db.close().unwrap();
    }
    let ins = spawn(&path, PW, &[]);
    let days = |q: &str| -> (u64, Vec<String>) {
        let v = ins.json("/api/memories", q);
        let mut c: Vec<String> = v["memories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["content"].as_str().unwrap().to_string())
            .collect();
        c.sort();
        (v["total"].as_u64().unwrap(), c)
    };
    // The memories list also holds the finding and the task (made now).
    assert_eq!(days("").0, 5);
    // Inclusive at both ends, and either end may be open.
    assert_eq!(
        days(&format!("since={}&until={}", t0 + day, t0 + 3 * day)).1,
        ["day 1", "day 2"]
    );
    assert_eq!(days(&format!("until={}", t0 + day)).1, ["day 0", "day 1"]);
    assert_eq!(
        days(&format!("since={}&until={}", t0 + day, t0 + day)),
        (1, vec!["day 1".to_string()])
    );
    assert_eq!(
        days(&format!("since={}&until={}", t0 + 1, t0 + day - 1)).0,
        0
    );
    // With the other filters; open-ended since reaches today's records.
    assert_eq!(
        days(&format!("since={}&type=semantic", t0 + day)).1,
        ["day 1", "day 2"]
    );
    assert_eq!(days(&format!("since={}", t0 + day)).0, 4);
    // An empty value is no bound.
    assert_eq!(days("since=&until=").0, 5);

    // Findings and tasks were made now.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let f = ins.json("/api/findings", &format!("since={}", now - day));
    assert_eq!(
        (f["total"].as_u64(), f["findings"].as_array().map(Vec::len)),
        (Some(1), Some(1))
    );
    let f = ins.json("/api/findings", &format!("since={}", now + day));
    assert_eq!(f["total"], 0, "the total follows the range");
    assert!(
        f["counts"].as_array().unwrap().is_empty(),
        "so do the counts"
    );
    let f = ins.json("/api/findings", &format!("until={}&status=open", now - day));
    assert!(f["findings"].as_array().unwrap().is_empty());
    for q in ["", "date=created", "date=updated"] {
        let t = ins.json("/api/tasks", &format!("{q}&since={}", now - day));
        assert_eq!(t["total"], 1, "{q}");
        let t = ins.json("/api/tasks", &format!("{q}&until={}", now - day));
        assert_eq!(t["total"], 0, "{q}");
    }

    // Malformed values are a 400 with the reason, on every route.
    for (route, q) in [
        ("/api/memories", "since=yesterday"),
        ("/api/memories", "until=1.5"),
        ("/api/findings", "since=1e9"),
        ("/api/tasks", "date=bogus"),
        ("/api/tasks", "until=abc&date=updated"),
    ] {
        let (status, body) = ins.get(route, q);
        assert_eq!(status, 400, "{route}?{q}: {body}");
        assert!(body.contains("error"), "{body}");
    }

    // The page: date inputs on the dated tabs, and the tab in the hash.
    let page = ins.get("/", "").1;
    assert!(page.contains(r#"type: "date""#), "date inputs");
    assert!(page.contains("since") && page.contains("until"));
    assert!(page.contains("location.hash"));
    for sink in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
    ] {
        assert!(!page.contains(sink), "the page uses {sink}");
    }
}

#[test]
fn a_merged_file_counts_its_conflicts_and_lists_them() {
    // v0.21.0 (13.7): two copies edit one fact differently; the merge keeps
    // the newer and a flagged conflict copy of the other text. The
    // inspector counts it and lists it under the conflict filter.
    let dir = tempfile::tempdir().unwrap();
    let cfg = || MnemoConfig {
        dimensions: 4,
        kdf: KdfParams::fast(),
        ..Default::default()
    };
    let base = dir.path().join("base.mnemo");
    let mut db = Mnemo::create(&base, PW, cfg()).unwrap();
    let fact = db
        .remember(Memory::new(
            "the base fact",
            MemoryType::Semantic,
            vec![1.0, 0.5, 0.25, 1.0],
        ))
        .unwrap();
    db.close().unwrap();
    let (a, b) = (dir.path().join("a.mnemo"), dir.path().join("b.mnemo"));
    for (path, text, x) in [(&a, "edited in a", 2.0), (&b, "edited in b", 3.0)] {
        std::fs::copy(&base, path).unwrap();
        let mut db = Mnemo::open(path, PW).unwrap();
        db.update(
            &fact,
            MemoryPatch {
                content: Some(text.into()),
                vector: Some(vec![x, 0.5, 0.25, 1.0]),
                ..Default::default()
            },
        )
        .unwrap();
        db.close().unwrap();
    }
    let out = dir.path().join("out.mnemo");
    let r = Mnemo::merge_files(
        &a,
        MergeSecret::Passphrase(PW),
        &b,
        MergeSecret::Passphrase(PW),
        &out,
        &MergeOptions::default(),
    )
    .unwrap();
    assert_eq!(r.conflict_ids.len(), 1);
    let ins = spawn(&out, PW, &[]);
    assert_eq!(ins.json("/api/about", "")["conflicts"], 1);
    assert_eq!(ins.json("/api/memories", "")["total"], 2);
    let flagged = ins.json("/api/memories", "conflict=yes");
    assert_eq!(flagged["total"], 1);
    let m = &flagged["memories"][0];
    assert_eq!(m["id"], r.conflict_ids[0].to_string());
    assert_eq!(m["conflict"], true);
    // An input has none.
    drop(ins);
    let ins = spawn(&a, PW, &[]);
    assert_eq!(ins.json("/api/about", "")["conflicts"], 0);
    assert_eq!(ins.json("/api/memories", "conflict=yes")["total"], 0);
}

/// Extract every `#RGB` / `#RRGGBB` hex color token (uppercased) from `text`.
fn extract_hex_colors(text: &str) -> std::collections::BTreeSet<String> {
    let bytes = text.as_bytes();
    let mut out = std::collections::BTreeSet::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                end += 1;
            }
            let len = end - start;
            if (len == 3 || len == 6) && (end == bytes.len() || !bytes[end].is_ascii_alphanumeric())
            {
                let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
                if prev_ok {
                    out.insert(format!("#{}", text[start..end].to_ascii_uppercase()));
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// v0.22.1 (`spec.v0212-inspect`, `REV-024.5`, `REV-025.1`): verify brand-color
/// compliance (every hex in `inspect.html` comes from `docs/brand.md`), default
/// `#overview` + legacy hashes, all 5 new GET routes, `brain: "project"`, live
/// waiter sidecar refresh on `/api/reload?if_changed=1` without KDF, zero
/// `group_key` leak, placeholder-turn sizing note, and strictly read-only zero
/// file mutation.
#[test]
fn v0221_brand_refresh_overview_messages_live_waiters_and_zero_mutation() {
    use mnemo_engine::{
        sidecar_notes, FindingSpec, SyncInitOptions, TaskSpec, MNEMO_META_VISIBILITY,
    };

    // 1. Brand hex color audit: every hex in inspect.html must appear in docs/brand.md.
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let brand_md =
        std::fs::read_to_string(manifest_dir.join("../docs/brand.md")).expect("docs/brand.md");
    let inspect_html = std::fs::read_to_string(manifest_dir.join("src/bin/mnemo/inspect.html"))
        .expect("inspect.html");
    let allowed = extract_hex_colors(&brand_md);
    let used = extract_hex_colors(&inspect_html);
    assert!(!used.is_empty(), "inspect.html should contain brand hexes");
    for hex in &used {
        assert!(
            allowed.contains(hex),
            "inspect.html uses non-brand hex color {hex} (not in docs/brand.md)"
        );
    }

    // 2. Build a rich brain: sync enabled (must never leak group_key), turns
    //    with >25% marker-only placeholders, agents, tasks, findings, public &
    //    private messages.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("project.mnemo");
    let sync_dir = dir.path().join("sync-out");
    let group_key_hex: String;
    {
        let cfg = MnemoConfig {
            dimensions: 4,
            kdf: KdfParams::fast(),
            ..Default::default()
        };
        let mut db = Mnemo::create(&path, PW, cfg).unwrap();
        db.set_embedder(Words).unwrap();
        db.remember_keyed(
            Memory::new(
                "Decision: refresh inspect on brand",
                MemoryType::Semantic,
                vec![1.0, 0.5, 0.25, 1.0],
            )
            .with_agent("planner-a"),
            "decision.inspect-refresh",
        )
        .unwrap();

        // 4 turns: 3 marker-only placeholders + 1 real text -> 75% > 25% threshold.
        let turns = vec![
            ThreadTurn {
                turn_id: "t0".into(),
                role: "assistant".into(),
                content: "[tool_use name=Bash]".into(),
                timestamp: Some(1_794_389_400),
            },
            ThreadTurn {
                turn_id: "t1".into(),
                role: "assistant".into(),
                content: "[thinking]".into(),
                timestamp: Some(1_794_389_401),
            },
            ThreadTurn {
                turn_id: "t2".into(),
                role: "assistant".into(),
                content: "[tool_use name=Read]".into(),
                timestamp: Some(1_794_389_402),
            },
            ThreadTurn {
                turn_id: "t3".into(),
                role: "user".into(),
                content: "Ship the emnemo inspect brand refresh".into(),
                timestamp: Some(1_794_389_403),
            },
        ];
        db.ingest_thread("ui-thread", &turns).unwrap();
        db.essence_add(
            EssenceScope::Project,
            EssenceSection::State,
            "Building v0.22.1 inspect refresh",
            None,
        )
        .unwrap();

        // Enable sync so we can verify zero group_key leakage.
        let init = db
            .sync_init(&SyncInitOptions {
                device_label: Some("mac-inspect".into()),
                default_dir: Some(sync_dir),
                allow_git_repo: false,
            })
            .unwrap();
        group_key_hex = init.state.group_id.clone();

        // Presence, tasks, messages, findings.
        db.set_author(Some("planner-a".into()));
        db.touch_presence(Some("planner"), Some("mcp")).unwrap();
        db.set_author(Some("worker-a".into()));
        db.touch_presence(Some("worker"), Some("mcp")).unwrap();

        db.set_author(Some("planner-a".into()));
        let mut t1 = TaskSpec::new("Refresh inspect page");
        t1.slug = Some("v0221-3".into());
        t1.role = Some("worker".into());
        db.task_add(&t1).unwrap();
        let mut t2 = TaskSpec::new("Blocked release gate");
        t2.slug = Some("v0221-4".into());
        t2.role = Some("worker".into());
        db.task_add(&t2).unwrap();

        db.set_author(Some("worker-a".into()));
        db.task_take("v0221-3", Some("worker")).unwrap();
        db.task_take("v0221-4", Some("worker")).unwrap();
        db.task_update("v0221-4", Some("blocked"), Some("needs approval"), None)
            .unwrap();

        db.set_author(Some("planner-a".into()));
        db.post(
            "worker-a",
            "READ: v0221-3",
            "Start inspect refresh",
            &["v0221-3".into()],
            None,
            Some("planner-a"),
            None,
        )
        .unwrap();
        let priv_m = db
            .post(
                "worker-a",
                "PRIVATE-SECRET-MSG",
                "hidden body",
                &[],
                None,
                Some("planner-a"),
                None,
            )
            .unwrap();
        let mut pmeta = serde_json::Map::new();
        pmeta.insert(
            MNEMO_META_VISIBILITY.into(),
            Value::String("private".into()),
        );
        db.update(
            &priv_m.id,
            MemoryPatch {
                metadata: Some(pmeta),
                ..Default::default()
            },
        )
        .unwrap();

        db.set_author(Some("reviewer-a".into()));
        db.finding_add(&FindingSpec::new(
            "REV-025.1",
            "DX/DOCS",
            "MEDIUM",
            "Terminal and inspect brand alignment",
        ))
        .unwrap();
        db.close().unwrap();
    }

    let before = std::fs::read(&path).unwrap();
    let ins = spawn(&path, PW, &[]);

    // 3. Page markup checks: wordmark, logo.svg paths, default #overview, legacy
    //    tabs, Brain picker, read-only badge, auto-refresh, theme toggle, zero sinks.
    let page = ins.get("/", "").1;
    assert!(page.contains("<title>emnemo inspect</title>"));
    assert!(page.contains("<em>em</em>nemo"));
    assert!(page.contains("viewBox=\"0 0 64 64\""));
    assert!(page.contains("data-view=\"overview\" class=\"on\""));
    assert!(page.contains("data-view=\"messages\""));
    for tab in [
        "overview",
        "memories",
        "keys",
        "threads",
        "tasks",
        "findings",
        "messages",
        "snapshots",
        "about",
    ] {
        assert!(
            page.contains(&format!("data-view=\"{tab}\"")),
            "missing tab {tab}"
        );
    }
    assert!(page.contains("id=\"brain-picker\""));
    assert!(page.contains("read-only view"));
    assert!(page.contains("id=\"auto-refresh\""));
    assert!(page.contains("id=\"theme-toggle\""));
    assert!(page.contains("localStorage.setItem"));
    assert!(page.contains(":root:not([data-theme=\"light\"])"));
    assert!(page.contains(":root[data-theme=\"dark\"]"));
    for sink in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
    ] {
        assert!(!page.contains(sink), "forbidden HTML sink {sink}");
    }

    // 4. Every route carries `brain: "project"` and zero `group_key` leak.
    for route in [
        "/api/about",
        "/api/overview",
        "/api/messages",
        "/api/presence",
        "/api/size",
        "/api/coordination",
        "/api/memories",
        "/api/threads",
        "/api/tasks",
        "/api/findings",
        "/api/snapshots",
    ] {
        let (st, raw) = ins.get(route, "");
        assert_eq!(st, 200, "{route}: {raw}");
        assert!(!raw.contains("group_key"), "{route} leaked group_key!");
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["brain"], "project", "{route} missing brain:'project'");
    }
    let keys = ins.json("/api/keys", "");
    assert_eq!(keys[0]["brain"], "project");

    // 5. Verify /api/overview tiles, attention, recent.
    // v0.24.0 (`decision.turn-markers-fold`): the 3 consecutive leading
    // marker-only turns collapse into 1 standalone folded marker record, so
    // total=2, marker_only=1 (50% > 25%), real_text=1.
    let ov = ins.json("/api/overview", "");
    assert_eq!(ov["tiles"]["turns"]["total"], 2);
    assert_eq!(ov["tiles"]["turns"]["marker_only"], 1);
    assert_eq!(ov["tiles"]["turns"]["real_text"], 1);
    assert_eq!(ov["tiles"]["tasks"]["active"], 1);
    assert_eq!(ov["tiles"]["tasks"]["blocked"], 1);
    assert_eq!(ov["tiles"]["messages"]["unread"], 1);
    assert_eq!(ov["tiles"]["essence"]["project"], 1);
    assert_eq!(ov["attention"]["active_tasks"].as_array().unwrap().len(), 1);
    assert_eq!(
        ov["attention"]["blocked_tasks"].as_array().unwrap().len(),
        1
    );
    assert!(ov["attention"]["conflicts"].as_array().unwrap().is_empty());
    assert!(!ov["recent"].as_array().unwrap().is_empty());

    // 6. Verify /api/size placeholder-turn note (>25% marker-only turns).
    let sz = ins.json("/api/size", "");
    assert_eq!(sz["total_turns"], 2);
    assert_eq!(sz["marker_only_turns"], 1);
    assert_eq!(sz["show_placeholder_note"], true);
    assert!(sz["file_bytes"].as_u64().unwrap() > 0);
    assert_eq!(
        sz["vector_bytes"].as_u64().unwrap()
            + sz["records_and_indexes_bytes"].as_u64().unwrap()
            + sz["snapshot_pinned_bytes"].as_u64().unwrap(),
        sz["file_bytes"].as_u64().unwrap()
    );

    // 7. Verify /api/messages filtering and private-message exclusion.
    let msgs = ins.json("/api/messages", "");
    assert_eq!(msgs["total"], 1);
    assert_eq!(msgs["unread"], 1);
    assert_eq!(msgs["messages"][0]["subject"], "READ: v0221-3");
    assert_eq!(
        ins.json("/api/messages", "agent=planner-a&state=unread")["messages"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(ins.json("/api/messages", "state=acked")["messages"]
        .as_array()
        .unwrap()
        .is_empty());

    // 8. Live waiter sidecar visibility WITHOUT reopening file (idle /api/reload?if_changed=1).
    let pid = std::process::id();
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    sidecar_notes::write(
        &path,
        &sidecar_notes::wait_note_name("planner-a"),
        &format!("v1 tok-live {pid} waiting {now_s}"),
    )
    .unwrap();
    let poll = ins.json("/api/reload", "if_changed=1");
    assert_eq!(poll["brain"], "project");
    assert_eq!(
        poll["reloaded"], false,
        "unchanged file must skip KDF reload"
    );
    assert_eq!(poll["waiters_refreshed"], true);

    let pres = ins.json("/api/presence", "");
    let planner = pres["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent"] == "planner-a")
        .expect("planner-a in /api/presence");
    assert_eq!(planner["waiter"]["pid"], pid);
    assert_eq!(planner["status_label"], "waiting");

    let coord = ins.json("/api/coordination", "");
    assert_eq!(coord["brain"], "project");
    assert_eq!(coord["brain_stats"]["sync_enabled"], true);
    assert_eq!(
        coord["brain_stats"]["sync"]["group_prefix"],
        &group_key_hex[..16]
    );
    let c_planner = coord["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent"] == "planner-a")
        .expect("planner-a in /api/coordination");
    assert_eq!(c_planner["waiter"]["pid"], pid);
    assert_eq!(c_planner["status_label"], "waiting");

    // 9. Strictly read-only: brain file bytes untouched across all routes.
    drop(ins);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "new inspect routes must never mutate the brain file"
    );
}
