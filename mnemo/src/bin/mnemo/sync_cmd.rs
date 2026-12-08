//! v0.22.0 step 4 (`REV-024.1..3`, `RB-021.7`): CLI `mnemo sync` subcommands.
//!
//! Every subcommand supports `--format text|json`, resolves `--brain` (or the
//! project brain when omitted), respects `--passphrase` / `--key-file` /
//! keychain, and NEVER prints `group_key`.
//!
//! Read-only commands (`status` and `import --dry-run`) strictly open via
//! `open_read_only_waiting` so they never acquire a write lock or burn
//! `wal_seq`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::{Subcommand, ValueEnum};
use mnemo_engine::{
    Mnemo, SyncCloneOptions, SyncExportOptions, SyncExportReport, SyncFolderOptions,
    SyncFolderReport, SyncImportOptions, SyncImportReport, SyncInitOptions, SyncInitReport,
    SyncNewReplicaOptions, SyncReplicaReport, SyncSince, SyncStatusReport,
};
use serde_json::json;

/// Output format for `mnemo sync` subcommands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SyncFormat {
    /// Human-readable text summary and tables.
    Text,
    /// Machine-readable JSON (full 32-char hex IDs, secret-free).
    Json,
}

/// Subcommands under `mnemo sync`.
#[derive(Subcommand)]
pub enum SyncCmd {
    /// Initialize encrypted folder sync on this brain.
    Init {
        /// Optional human-readable device label for this replica (encrypted).
        #[arg(long)]
        label: Option<String>,
        /// Optional local-only default sync directory (sticky on this machine).
        #[arg(long = "dir", value_name = "DIR")]
        sync_dir: Option<PathBuf>,
        /// Allow placing the sync directory inside a dedicated private git repo.
        #[arg(long)]
        allow_git_repo: bool,
    },
    /// Write a checked, ready-to-transfer replica clone for another device.
    Clone {
        /// Destination path for the cloned `.mnemo` replica file.
        out_file: PathBuf,
        /// Optional device label for the new replica.
        #[arg(long)]
        label: Option<String>,
    },
    /// Mint a fresh replica identity after copying a `.mnemo` file onto another device.
    NewReplica {
        /// Optional new device label for this replica.
        #[arg(long)]
        label: Option<String>,
    },
    /// Rebind this replica's path+host origin guard after moving or renaming the file.
    Rebind,
    /// Set (or `--clear`) the local-only default sync directory for this brain.
    SetDir {
        /// Directory for encrypted sync envelopes (omit with `--clear`).
        #[arg(value_name = "DIR")]
        sync_dir: Option<PathBuf>,
        /// Clear the sticky default sync directory.
        #[arg(long)]
        clear: bool,
        /// Allow a directory inside a dedicated private git sync repository.
        #[arg(long)]
        allow_git_repo: bool,
    },
    /// Export unexported local changes as encrypted `MNSYNC1` envelopes.
    Export {
        /// Target sync folder (falls back to `default_dir` if omitted).
        #[arg(value_name = "DIR")]
        sync_dir: Option<PathBuf>,
        /// What to export: `auto` (default), `all`, or a peer version vector
        /// (`{"<32-hex>": <seq>}` or `<32-hex>=<seq>,...`).
        #[arg(long, default_value = "auto")]
        since: String,
        /// Allow exporting into a dedicated private git sync repository.
        #[arg(long)]
        allow_git_repo: bool,
    },
    /// Incrementally import encrypted peer envelopes into this brain in place.
    Import {
        /// Sync folder or single `.mnsync` file (falls back to `default_dir` if omitted).
        #[arg(value_name = "PATH_OR_DIR")]
        path_or_dir: Option<PathBuf>,
        /// Plan the import strictly read-only without acquiring a write lock or mutating the brain.
        #[arg(long)]
        dry_run: bool,
        /// Allow reading from a dedicated private git sync repository.
        #[arg(long)]
        allow_git_repo: bool,
    },
    /// Export local changes then import peer envelopes in one command.
    #[command(name = "sync")]
    Sync {
        /// Sync folder (falls back to `default_dir` if omitted).
        #[arg(value_name = "DIR")]
        sync_dir: Option<PathBuf>,
        /// Allow syncing through a dedicated private git sync repository.
        #[arg(long)]
        allow_git_repo: bool,
    },
    /// Show sync identity, peer table, pending changes, conflicts, and folder notices.
    Status {
        /// Optional sync folder to scan (falls back to `default_dir` when set).
        #[arg(value_name = "DIR")]
        sync_dir: Option<PathBuf>,
        /// Allow scanning a dedicated private git sync repository.
        #[arg(long)]
        allow_git_repo: bool,
    },
}

fn short_hex(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn parse_since(raw: &str) -> Result<SyncSince, String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("auto") {
        return Ok(SyncSince::Auto);
    }
    if trimmed.eq_ignore_ascii_case("all") {
        return Ok(SyncSince::All);
    }
    if trimmed.starts_with('{') {
        let map: BTreeMap<String, u64> = serde_json::from_str(trimmed)
            .map_err(|e| format!("invalid --since JSON vector: {e}"))?;
        validate_vector_keys(&map)?;
        return Ok(SyncSince::Vector(map));
    }
    if trimmed.contains('=') {
        let mut map = BTreeMap::new();
        for part in trimmed.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let (k, v) = part.split_once('=').ok_or_else(|| {
                format!("invalid --since entry {part:?}: expected <32-char-hex>=<seq>")
            })?;
            let seq = v
                .trim()
                .parse::<u64>()
                .map_err(|e| format!("invalid sequence number in --since {part:?}: {e}"))?;
            map.insert(k.trim().to_string(), seq);
        }
        validate_vector_keys(&map)?;
        return Ok(SyncSince::Vector(map));
    }
    Err(format!(
        "invalid --since {raw:?}: expected `auto`, `all`, JSON `{{\"<replica_hex>\": <seq>}}`, \
         or `<replica_hex>=<seq>,...`"
    ))
}

fn validate_vector_keys(map: &BTreeMap<String, u64>) -> Result<(), String> {
    for k in map.keys() {
        let ok = k.len() == 32 && k.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !ok {
            return Err(format!(
                "invalid replica ID {k:?} in --since vector: expected 32 lowercase hex chars"
            ));
        }
    }
    Ok(())
}

fn emit_json<T: serde::Serialize>(val: &T) -> Result<(), String> {
    let s = serde_json::to_string_pretty(val).map_err(|e| e.to_string())?;
    println!("{s}");
    Ok(())
}

fn print_init_text(r: &SyncInitReport) {
    println!(
        "Sync initialized: group {} · replica {}{} · epoch {}",
        short_hex(&r.state.group_id),
        short_hex(&r.state.replica_id),
        r.state
            .device_label
            .as_deref()
            .map(|l| format!(" ({l})"))
            .unwrap_or_default(),
        r.state.key_epoch
    );
    if let Some(dir) = &r.state.default_dir {
        println!("Default dir: {dir}");
    }
    if r.markerless_tombstones_added > 0 {
        println!(
            "Materialized {} legacy delete tombstone(s).",
            r.markerless_tombstones_added
        );
    }
}

fn print_replica_text(action: &str, r: &SyncReplicaReport) {
    println!(
        "{action}: group {} · replica {}{}",
        short_hex(&r.state.group_id),
        short_hex(&r.state.replica_id),
        r.state
            .device_label
            .as_deref()
            .map(|l| format!(" ({l})"))
            .unwrap_or_default(),
    );
    if r.previous_replica_id != r.state.replica_id {
        println!("Previous replica: {}", short_hex(&r.previous_replica_id));
    }
}

fn print_export_text(r: &SyncExportReport) {
    if r.envelopes.is_empty() {
        println!(
            "Export: up to date (0 new envelopes; local seq {}, dir {})",
            r.local_seq,
            r.group_dir.display()
        );
        return;
    }
    println!(
        "Exported {} record(s) in {} envelope(s) to {} (replica {}, local seq {})",
        r.records_exported,
        r.envelopes.len(),
        r.group_dir.display(),
        short_hex(&r.replica_id),
        r.local_seq
    );
    for env in &r.envelopes {
        println!(
            "  seq {:08}  {:7}  {} record(s)  {} B  {}",
            env.seq,
            env.visibility,
            env.records,
            env.sealed_bytes,
            env.path.file_name().and_then(|n| n.to_str()).unwrap_or("")
        );
    }
    if r.markerless_tombstones_added > 0 {
        println!(
            "Materialized {} legacy delete tombstone(s).",
            r.markerless_tombstones_added
        );
    }
}

fn print_import_text(r: &SyncImportReport) {
    let prefix = if r.dry_run {
        "Import (dry-run)"
    } else {
        "Import"
    };
    println!(
        "{prefix}: {} envelope(s) applied (+{} added, ~{} updated, -{} removed; {} conflict(s); \
         {} skipped applied, {} self)",
        r.envelopes_applied,
        r.records_added,
        r.records_updated,
        r.records_removed,
        r.conflicts_detected,
        r.skipped_applied,
        r.skipped_self,
    );
    if r.conflicts_detected > 0 {
        println!(
            "  -> {} conflict(s) flagged; run `mnemo inspect` to review and settle them.",
            r.conflicts_detected
        );
    }
    if !r.kept_keys.is_empty() {
        println!(
            "  -> {} concurrent keyed write(s) kept alongside a peer delete:",
            r.kept_keys.len()
        );
        for k in &r.kept_keys {
            println!(
                "     key={} kept={} deleted={}",
                k.key, k.kept_id, k.deleted_id
            );
        }
    }
    for g in &r.gaps {
        let who = match &g.peer_label {
            Some(l) => format!("{l} ({})", short_hex(&g.replica_id)),
            None => short_hex(&g.replica_id).to_string(),
        };
        let stub = g
            .matching_pending
            .as_ref()
            .map(|p| format!(" (waiting for {}: {})", p.file_name, p.reason))
            .unwrap_or_default();
        println!(
            "WARNING: sequence gap for {who}: expected seq {}, found {}{stub}",
            g.expected_seq, g.found_seq
        );
    }
    if !r.pending_files.is_empty() {
        println!(
            "Notice: {} pending/in-flight file(s) in sync folder:",
            r.pending_files.len()
        );
        for p in &r.pending_files {
            println!("  - {} ({})", p.file_name, p.reason);
        }
    }
    if !r.conflict_copies.is_empty() {
        println!(
            "WARNING: {} cloud-sync conflict copy file(s) in sync folder:",
            r.conflict_copies.len()
        );
        for c in &r.conflict_copies {
            println!("  - {} ({})", c.file_name, c.reason);
        }
    }
    for n in &r.notices {
        println!("Notice: {n}");
    }
}

fn print_folder_text(r: &SyncFolderReport) {
    print_export_text(&r.export);
    print_import_text(&r.import);
}

fn print_status_text(st: &SyncStatusReport) {
    if let Some(notice) = &st.origin_notice {
        println!("WARNING: {notice}");
    }
    println!(
        "Sync: enabled · group {} · replica {}{} · epoch {}",
        short_hex(&st.group_id),
        short_hex(&st.replica_id),
        st.device_label
            .as_deref()
            .map(|l| format!(" ({l})"))
            .unwrap_or_default(),
        st.key_epoch
    );
    println!(
        "Local seq: {} · Pending changes: {} · Unresolved conflicts: {}",
        st.local_seq, st.pending_changes, st.conflict_count
    );
    if st.conflict_count > 0 {
        println!(
            "  -> {} unresolved merge conflict(s); run `mnemo inspect` to review and settle.",
            st.conflict_count
        );
    }
    if let Some(dir) = &st.default_dir {
        println!("Default dir: {dir}");
    }
    if st.version_vector.is_empty() {
        println!("Peers: none");
    } else {
        println!("Peers ({}):", st.version_vector.len());
        println!(
            "  {:<10}  {:<20}  {:<8}  LAST IMPORT",
            "REPLICA", "LABEL", "SEQ"
        );
        for (rep_hex, seq) in &st.version_vector {
            let meta = st.peer_labels.get(rep_hex);
            let label = meta.and_then(|m| m.label.as_deref()).unwrap_or("-");
            let last = meta
                .and_then(|m| m.last_imported_at)
                .map(|t| t.to_string())
                .unwrap_or_else(|| "-".into());
            println!(
                "  {:<10}  {:<20}  {:<8}  {}",
                short_hex(rep_hex),
                label,
                seq,
                last
            );
        }
    }
    if let Some(dir) = &st.scanned_dir {
        println!(
            "Folder: {} ({} ready remote envelope(s))",
            dir.display(),
            st.pending_remote_envelopes
        );
    }
    for g in &st.gaps {
        let who = match &g.peer_label {
            Some(l) => format!("{l} ({})", short_hex(&g.replica_id)),
            None => short_hex(&g.replica_id).to_string(),
        };
        let stub = g
            .matching_pending
            .as_ref()
            .map(|p| format!(" (waiting for {}: {})", p.file_name, p.reason))
            .unwrap_or_default();
        println!(
            "WARNING: sequence gap for {who}: expected seq {}, found {}{stub}",
            g.expected_seq, g.found_seq
        );
    }
    if !st.pending_files.is_empty() {
        println!(
            "Notice: {} pending/in-flight file(s) in sync folder:",
            st.pending_files.len()
        );
        for p in &st.pending_files {
            println!("  - {} ({})", p.file_name, p.reason);
        }
    }
    if !st.conflict_copies.is_empty() {
        println!(
            "WARNING: {} cloud-sync conflict copy file(s) in sync folder:",
            st.conflict_copies.len()
        );
        for c in &st.conflict_copies {
            println!("  - {} ({})", c.file_name, c.reason);
        }
    }
}

/// Dispatch `mnemo sync <subcommand>`.
pub(crate) fn run(
    cmd: SyncCmd,
    brain: &str,
    format: SyncFormat,
    open_ro_fn: impl FnOnce(&str) -> Result<Mnemo, String>,
    open_rw_fn: impl FnOnce(&str, &str) -> Result<Mnemo, String>,
) -> Result<(), String> {
    match cmd {
        SyncCmd::Init {
            label,
            sync_dir: dir,
            allow_git_repo,
        } => {
            let mut db = open_rw_fn(brain, "sync init")?;
            let report = db
                .sync_init(&SyncInitOptions {
                    device_label: label,
                    default_dir: dir,
                    allow_git_repo,
                })
                .map_err(|e| e.to_string())?;
            db.close().map_err(|e| e.to_string())?;
            match format {
                SyncFormat::Json => emit_json(&report)?,
                SyncFormat::Text => print_init_text(&report),
            }
        }
        SyncCmd::Clone { out_file, label } => {
            let mut db = open_rw_fn(brain, "sync clone")?;
            let report = db
                .sync_clone(
                    &out_file,
                    &SyncCloneOptions {
                        device_label: label,
                    },
                )
                .map_err(|e| e.to_string())?;
            db.close().map_err(|e| e.to_string())?;
            match format {
                SyncFormat::Json => emit_json(&report)?,
                SyncFormat::Text => {
                    println!(
                        "Cloned replica to {}: group {} · replica {}{} ({} records, {} B)",
                        report.path.display(),
                        short_hex(&report.state.group_id),
                        short_hex(&report.state.replica_id),
                        report
                            .state
                            .device_label
                            .as_deref()
                            .map(|l| format!(" ({l})"))
                            .unwrap_or_default(),
                        report.records,
                        report.bytes,
                    );
                }
            }
        }
        SyncCmd::NewReplica { label } => {
            let mut db = open_rw_fn(brain, "sync new-replica")?;
            let report = db
                .sync_new_replica(&SyncNewReplicaOptions {
                    device_label: label,
                })
                .map_err(|e| e.to_string())?;
            db.close().map_err(|e| e.to_string())?;
            match format {
                SyncFormat::Json => emit_json(&report)?,
                SyncFormat::Text => print_replica_text("Minted new replica", &report),
            }
        }
        SyncCmd::Rebind => {
            let mut db = open_rw_fn(brain, "sync rebind")?;
            let report = db.sync_rebind().map_err(|e| e.to_string())?;
            db.close().map_err(|e| e.to_string())?;
            match format {
                SyncFormat::Json => emit_json(&report)?,
                SyncFormat::Text => print_replica_text("Rebound origin", &report),
            }
        }
        SyncCmd::SetDir {
            sync_dir: dir,
            clear,
            allow_git_repo,
        } => {
            if clear && dir.is_some() {
                return Err("`sync set-dir` accepts either `<DIR>` or `--clear`, not both".into());
            }
            if !clear && dir.is_none() {
                return Err("`sync set-dir` requires `<DIR>` (or `--clear`)".into());
            }
            let mut db = open_rw_fn(brain, "sync set-dir")?;
            let saved = db
                .sync_set_dir(dir.as_deref(), allow_git_repo)
                .map_err(|e| e.to_string())?;
            db.close().map_err(|e| e.to_string())?;
            match format {
                SyncFormat::Json => emit_json(&json!({
                    "default_dir": saved.as_ref().map(|p| p.display().to_string()),
                }))?,
                SyncFormat::Text => match saved {
                    Some(p) => println!("Default sync dir set to {}", p.display()),
                    None => println!("Default sync dir cleared."),
                },
            }
        }
        SyncCmd::Export {
            sync_dir: dir,
            since,
            allow_git_repo,
        } => {
            let since = parse_since(&since)?;
            let mut db = open_rw_fn(brain, "sync export")?;
            let report = db
                .sync_export(
                    dir.as_deref(),
                    &SyncExportOptions {
                        since,
                        allow_git_repo,
                        max_chunk_bytes: None,
                    },
                )
                .map_err(|e| e.to_string())?;
            db.close().map_err(|e| e.to_string())?;
            match format {
                SyncFormat::Json => emit_json(&report)?,
                SyncFormat::Text => print_export_text(&report),
            }
        }
        SyncCmd::Import {
            path_or_dir,
            dry_run,
            allow_git_repo,
        } => {
            let opts = SyncImportOptions {
                allow_git_repo,
                now_ms: None,
            };
            let report = if dry_run {
                // RB-021.7: strictly read-only open (never acquires write lock or burns wal_seq).
                let mut db = open_ro_fn(brain)?;
                let r = db
                    .sync_import_dry_run(path_or_dir.as_deref(), &opts)
                    .map_err(|e| e.to_string())?;
                db.close().map_err(|e| e.to_string())?;
                r
            } else {
                let mut db = open_rw_fn(brain, "sync import")?;
                let r = db
                    .sync_import(path_or_dir.as_deref(), &opts)
                    .map_err(|e| e.to_string())?;
                db.close().map_err(|e| e.to_string())?;
                r
            };
            match format {
                SyncFormat::Json => emit_json(&report)?,
                SyncFormat::Text => print_import_text(&report),
            }
        }
        SyncCmd::Sync {
            sync_dir: dir,
            allow_git_repo,
        } => {
            let opts = SyncFolderOptions {
                export: SyncExportOptions {
                    since: SyncSince::Auto,
                    allow_git_repo,
                    max_chunk_bytes: None,
                },
                import: SyncImportOptions {
                    allow_git_repo,
                    now_ms: None,
                },
            };
            let mut db = open_rw_fn(brain, "sync")?;
            let report = db
                .sync_folder(dir.as_deref(), &opts)
                .map_err(|e| e.to_string())?;
            db.close().map_err(|e| e.to_string())?;
            match format {
                SyncFormat::Json => emit_json(&report)?,
                SyncFormat::Text => print_folder_text(&report),
            }
        }
        SyncCmd::Status {
            sync_dir: dir,
            allow_git_repo,
        } => {
            let mut db = open_ro_fn(brain)?;
            let status = db
                .sync_status(dir.as_deref(), allow_git_repo)
                .map_err(|e| e.to_string())?;
            db.close().map_err(|e| e.to_string())?;
            match status {
                None => match format {
                    SyncFormat::Json => emit_json(&json!({ "enabled": false }))?,
                    SyncFormat::Text => {
                        if crate::term::stdout_is_tty() {
                            let pen = crate::term::Pen::for_stdout(true, None);
                            let name = crate::term::brain_label(brain);
                            for line in pen.compact_header(Some("sync"), &name, "not enabled", None)
                            {
                                println!("{line}");
                            }
                            println!("{}", pen.hairline());
                        }
                        println!(
                            "Sync is not initialized on this brain.\n\
                             Run `mnemo sync init` to enable encrypted folder sync."
                        );
                    }
                },
                Some(st) => match format {
                    SyncFormat::Json => {
                        let mut val = serde_json::to_value(&st).map_err(|e| e.to_string())?;
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("enabled".into(), json!(true));
                        }
                        emit_json(&val)?;
                    }
                    SyncFormat::Text => {
                        if crate::term::stdout_is_tty() {
                            let pen = crate::term::Pen::for_stdout(true, None);
                            let name = crate::term::brain_label(brain);
                            let counts = format!(
                                "{} peers {} {} conf",
                                st.version_vector.len(),
                                pen.dot(),
                                st.conflict_count
                            );
                            for line in pen.compact_header(Some("sync"), &name, &counts, None) {
                                println!("{line}");
                            }
                            println!("{}", pen.hairline());
                        }
                        print_status_text(&st);
                    }
                },
            }
        }
    }
    Ok(())
}
