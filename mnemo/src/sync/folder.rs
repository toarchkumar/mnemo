//! 3-bucket shared-folder scanner for `MNSYNC1` change-set envelopes
//! (`REV-024.2`, `RB-021.5`, `RB-021.7`).
//!
//! Every entry in `<DIR>/<group_prefix>` is classified explicitly:
//! - **Valid envelope:** `<32-hex replica_id>-<seq>.mnsync` (sorted numerically
//!   by `u64` `seq >= 1`), unless marked dataless (`SF_DATALESS` on macOS).
//! - **Bucket A (silently ignored OS metadata):** `.DS_Store`, `._*`,
//!   `Thumbs.db`, `desktop.ini`, `.stfolder`, `.stignore`, `.localized`.
//! - **Bucket B (non-fatal pending/in-flight notice):** `*.icloud`,
//!   `.syncthing.*.tmp`, `*.tmp`, `*.part`, `*.crdownload`, and macOS
//!   `SF_DATALESS` placeholders, extracting `(replica_id, seq)` when possible
//!   so sequence-gap errors can point directly at an undownloaded stub.
//! - **Bucket C (loud warning on cloud conflict copies):** Dropbox
//!   `*(conflicted copy*`, Syncthing `*.sync-conflict-*`, and iCloud/Finder
//!   bounced copies (`* 2.mnsync`, `* copy.mnsync`, etc.).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{MnemoError, Result};
use crate::sync::state::decode_hex_16;

/// macOS APFS File Provider `SF_DATALESS` flag (`<sys/stat.h>` bit 30).
#[cfg(target_os = "macos")]
const SF_DATALESS: u32 = 0x4000_0000;

/// One valid `.mnsync` file found during a folder scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedEnvelope {
    /// Full path to the `.mnsync` file.
    pub path: PathBuf,
    /// 32-char lowercase hex replica ID parsed from the filename.
    pub replica_id: String,
    /// 1-based sequence number parsed numerically as `u64` (`RB-021.5`).
    pub seq: u64,
}

/// Bucket B: an undownloaded or in-flight file noticed in the sync folder
/// (`REV-024.2`). Non-fatal; surfaced so users never get a false "up to date"
/// or cryptic sequence-gap error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingFileNotice {
    /// Full path of the pending/placeholder file.
    pub path: PathBuf,
    /// File name only.
    pub file_name: String,
    /// Parsed 32-char lowercase hex replica ID if recognizable from the stub name.
    pub replica_id: Option<String>,
    /// Parsed sequence number if recognizable from the stub name.
    pub seq: Option<u64>,
    /// Human-readable reason (e.g. `"iCloud placeholder (not yet downloaded)"`).
    pub reason: String,
}

/// Bucket C: a cloud-sync conflict copy of a `.mnsync` envelope (`REV-024.2`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictCopyWarning {
    /// Full path of the conflict copy.
    pub path: PathBuf,
    /// File name only.
    pub file_name: String,
    /// Human-readable reason naming the detected cloud conflict pattern.
    pub reason: String,
}

/// Result of scanning `<DIR>/<group_prefix>`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderScan {
    /// Valid `.mnsync` envelopes grouped by 32-char lowercase hex `replica_id`,
    /// sorted strictly by numeric `u64` `seq` ascending.
    pub by_replica: BTreeMap<String, Vec<ScannedEnvelope>>,
    /// Bucket B: undownloaded or in-flight files.
    pub pending_files: Vec<PendingFileNotice>,
    /// Bucket C: cloud-sync conflict copies of `.mnsync` files.
    pub conflict_copies: Vec<ConflictCopyWarning>,
    /// Count of silently ignored OS metadata entries (Bucket A).
    pub ignored_os_metadata: usize,
}

/// Parse an exact valid envelope filename: `<32-char lowercase hex>-<seq>.mnsync`
/// with `seq >= 1`.
pub(crate) fn parse_envelope_filename(name: &str) -> Option<(String, u64)> {
    let stem = name.strip_suffix(".mnsync")?;
    let (rep, seq_str) = stem.split_once('-')?;
    decode_hex_16(rep)?;
    if !seq_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seq = seq_str.parse::<u64>().ok()?;
    if seq == 0 {
        return None;
    }
    Some((rep.to_string(), seq))
}

/// Try to extract `(replica_id, seq)` from a cloud placeholder / temp filename:
/// - iCloud stub: `.<replica>-<seq>.mnsync.icloud` or `<replica>-<seq>.mnsync.icloud`
/// - Syncthing temp: `.syncthing.<replica>-<seq>.mnsync.tmp`
/// - Generic temp: `<replica>-<seq>.mnsync.tmp`, `<replica>-<seq>.mnsync.part`,
///   `<replica>-<seq>.mnsync.mnsync-...tmp`
fn extract_pending_envelope_id(name: &str) -> (Option<String>, Option<u64>) {
    let trimmed = name
        .strip_prefix(".syncthing.")
        .or_else(|| name.strip_prefix('.'))
        .unwrap_or(name);
    if let Some(idx) = trimmed.find(".mnsync") {
        let candidate = &trimmed[..idx + ".mnsync".len()];
        if let Some((rep, seq)) = parse_envelope_filename(candidate) {
            return (Some(rep), Some(seq));
        }
    }
    (None, None)
}

/// Bucket A: OS / sync-daemon housekeeping metadata to ignore silently (`REV-024.2`).
fn is_os_metadata(name: &str) -> bool {
    if name.starts_with("._") {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".ds_store" | "thumbs.db" | "desktop.ini" | ".stfolder" | ".stignore" | ".localized"
    )
}

/// Bucket B: undownloaded or in-flight placeholder filename patterns (`REV-024.2`).
fn classify_pending_filename(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".icloud") {
        return Some("iCloud placeholder (not yet downloaded)");
    }
    if lower.starts_with(".syncthing.") && lower.ends_with(".tmp") {
        return Some("Syncthing transfer in progress");
    }
    if lower.ends_with(".tmp") || lower.ends_with(".part") || lower.ends_with(".crdownload") {
        return Some("in-flight partial/temporary file");
    }
    None
}

/// Bucket C: cloud-sync conflict copies of `.mnsync` envelopes (`REV-024.2`).
fn classify_conflict_copy(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    if !lower.contains(".mnsync") {
        return None;
    }
    if lower.contains("conflicted copy") {
        return Some("Dropbox conflicted copy of a sync envelope");
    }
    if lower.contains(".sync-conflict-") {
        return Some("Syncthing conflict copy of a sync envelope");
    }
    if let Some(stem) = name.strip_suffix(".mnsync") {
        // Bounced copy from iCloud Drive / Finder / OneDrive:
        // `<replica>-<seq> 2.mnsync`, `<replica>-<seq> 3.mnsync`, `<replica>-<seq> copy.mnsync`,
        // `<replica>-<seq> (1).mnsync`.
        if let Some((before_space, suffix)) = stem.rsplit_once(' ') {
            let suffix_lower = suffix.to_ascii_lowercase();
            let is_copy_suffix = suffix.bytes().all(|b| b.is_ascii_digit())
                || suffix_lower == "copy"
                || (suffix.starts_with('(')
                    && suffix.ends_with(')')
                    && suffix.len() > 2
                    && suffix[1..suffix.len() - 1]
                        .bytes()
                        .all(|b| b.is_ascii_digit()));
            if is_copy_suffix
                && parse_envelope_filename(&format!("{before_space}.mnsync")).is_some()
            {
                return Some("cloud-sync duplicate/conflict copy of a sync envelope");
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn is_dataless_flags(flags: u32) -> bool {
    (flags & SF_DATALESS) != 0
}

/// Check if a file on macOS APFS is a dataless cloud placeholder (`SF_DATALESS`).
fn is_dataless_placeholder(meta: &std::fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        is_dataless_flags(meta.st_flags())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = meta;
        false
    }
}

/// Scan `group_dir` (`<DIR>/<group_prefix>`) into the 3 explicit buckets plus
/// valid `.mnsync` envelopes sorted numerically by `u64` `seq` (`REV-024.2`,
/// `RB-021.5`).
///
/// A non-existent `group_dir` returns an empty [`FolderScan`] (no error).
pub(crate) fn scan_group_dir(group_dir: &Path) -> Result<FolderScan> {
    let mut scan = FolderScan::default();
    if !group_dir.exists() {
        return Ok(scan);
    }
    if !group_dir.is_dir() {
        return Err(MnemoError::Invalid(format!(
            "sync folder {} is not a directory",
            group_dir.display()
        )));
    }

    let mut entries: Vec<(String, PathBuf, std::fs::Metadata)> = Vec::new();
    for entry in std::fs::read_dir(group_dir)? {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        entries.push((name, path, meta));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path, meta) in entries {
        if is_os_metadata(&name) {
            scan.ignored_os_metadata += 1;
            continue;
        }
        if meta.is_dir() {
            continue;
        }
        if let Some(reason) = classify_pending_filename(&name) {
            let (replica_id, seq) = extract_pending_envelope_id(&name);
            scan.pending_files.push(PendingFileNotice {
                path,
                file_name: name,
                replica_id,
                seq,
                reason: reason.to_string(),
            });
            continue;
        }
        if let Some(reason) = classify_conflict_copy(&name) {
            scan.conflict_copies.push(ConflictCopyWarning {
                path,
                file_name: name,
                reason: reason.to_string(),
            });
            continue;
        }
        if let Some((replica_id, seq)) = parse_envelope_filename(&name) {
            if is_dataless_placeholder(&meta) {
                scan.pending_files.push(PendingFileNotice {
                    path,
                    file_name: name,
                    replica_id: Some(replica_id),
                    seq: Some(seq),
                    reason: "dataless cloud placeholder (not yet downloaded)".to_string(),
                });
                continue;
            }
            scan.by_replica
                .entry(replica_id.clone())
                .or_default()
                .push(ScannedEnvelope {
                    path,
                    replica_id,
                    seq,
                });
        }
    }

    // Sort each replica's envelopes numerically by u64 seq (RB-021.5) and
    // reject duplicate seq representations (e.g. `-00000001.mnsync` and `-1.mnsync`).
    for (rep, list) in &mut scan.by_replica {
        list.sort_by(|a, b| a.seq.cmp(&b.seq).then_with(|| a.path.cmp(&b.path)));
        for pair in list.windows(2) {
            if pair[0].seq == pair[1].seq {
                return Err(MnemoError::Invalid(format!(
                    "duplicate sync envelope sequence {} for replica {} ({} and {})",
                    pair[0].seq,
                    rep,
                    pair[0].path.display(),
                    pair[1].path.display()
                )));
            }
        }
    }

    Ok(scan)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REP_A: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn three_bucket_classification_and_numeric_seq_sort() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();

        // Bucket A: OS metadata (silently ignored).
        for name in [
            ".DS_Store",
            "._0123456789abcdef0123456789abcdef-00000001.mnsync",
            "Thumbs.db",
            "desktop.ini",
            ".stfolder",
            ".stignore",
        ] {
            std::fs::write(dir.join(name), b"meta").unwrap();
        }

        // Bucket B: undownloaded / in-flight placeholders.
        std::fs::write(
            dir.join(format!(".{REP_A}-00000003.mnsync.icloud")),
            b"stub",
        )
        .unwrap();
        std::fs::write(
            dir.join(format!(".syncthing.{REP_A}-00000004.mnsync.tmp")),
            b"tmp",
        )
        .unwrap();
        std::fs::write(dir.join(format!("{REP_A}-00000005.mnsync.part")), b"part").unwrap();

        // Bucket C: cloud-sync conflict copies.
        std::fs::write(
            dir.join(format!(
                "{REP_A}-00000001 (Mac's conflicted copy 2026-12-07).mnsync"
            )),
            b"c1",
        )
        .unwrap();
        std::fs::write(
            dir.join(format!(
                "{REP_A}-00000001.sync-conflict-20261207-120000.mnsync"
            )),
            b"c2",
        )
        .unwrap();
        std::fs::write(dir.join(format!("{REP_A}-00000001 2.mnsync")), b"c3").unwrap();

        // Valid envelopes including 9-digit seq (> 99_999_999) to prove numeric u64 sort!
        std::fs::write(dir.join(format!("{REP_A}-100000000.mnsync")), b"e100m").unwrap();
        std::fs::write(dir.join(format!("{REP_A}-00000002.mnsync")), b"e2").unwrap();
        std::fs::write(dir.join(format!("{REP_A}-00000001.mnsync")), b"e1").unwrap();
        // seq == 0 must not be treated as a valid envelope.
        std::fs::write(dir.join(format!("{REP_A}-00000000.mnsync")), b"e0").unwrap();

        let scan = scan_group_dir(dir).unwrap();
        assert_eq!(scan.ignored_os_metadata, 6);
        assert_eq!(scan.pending_files.len(), 3);
        assert!(scan
            .pending_files
            .iter()
            .any(|p| p.replica_id.as_deref() == Some(REP_A) && p.seq == Some(3)));
        assert!(scan
            .pending_files
            .iter()
            .any(|p| p.replica_id.as_deref() == Some(REP_A) && p.seq == Some(4)));
        assert!(scan
            .pending_files
            .iter()
            .any(|p| p.replica_id.as_deref() == Some(REP_A) && p.seq == Some(5)));
        assert_eq!(scan.conflict_copies.len(), 3);

        let seqs: Vec<u64> = scan.by_replica[REP_A].iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2, 100_000_000]);
    }

    #[test]
    fn rejects_duplicate_numeric_seq_representations() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(format!("{REP_A}-00000001.mnsync")), b"a").unwrap();
        std::fs::write(tmp.path().join(format!("{REP_A}-1.mnsync")), b"b").unwrap();
        let err = scan_group_dir(tmp.path()).unwrap_err();
        assert!(err.to_string().contains("duplicate sync envelope"), "{err}");
    }

    #[test]
    fn classifier_edge_cases_and_negative_patterns() {
        // Pending reasons and negative non-tmp syncthing files.
        assert_eq!(
            classify_pending_filename(&format!(".syncthing.{REP_A}-00000001.mnsync.tmp")),
            Some("Syncthing transfer in progress")
        );
        assert_eq!(classify_pending_filename(".syncthing.keep"), None);
        assert_eq!(
            classify_pending_filename("foo.tmp"),
            Some("in-flight partial/temporary file")
        );
        assert_eq!(
            classify_pending_filename("foo.crdownload"),
            Some("in-flight partial/temporary file")
        );

        // Non-.mnsync files are never classified as sync conflict copies.
        assert_eq!(
            classify_conflict_copy("notes (Mac's conflicted copy 2026-12-07).txt"),
            None
        );
        assert_eq!(classify_conflict_copy("readme.sync-conflict-123.md"), None);

        // Bounced copy suffix forms: ` 2`, ` copy`, ` (1)` vs invalid ` ()`, ` (a)`, non-envelope prefix.
        assert!(classify_conflict_copy(&format!("{REP_A}-00000001 copy.mnsync")).is_some());
        assert!(classify_conflict_copy(&format!("{REP_A}-00000001 (1).mnsync")).is_some());
        assert!(classify_conflict_copy(&format!("{REP_A}-00000001 (12).mnsync")).is_some());
        assert_eq!(
            classify_conflict_copy(&format!("{REP_A}-00000001 ().mnsync")),
            None
        );
        assert_eq!(
            classify_conflict_copy(&format!("{REP_A}-00000001 (a).mnsync")),
            None
        );
        assert_eq!(
            classify_conflict_copy(&format!("{REP_A}-00000001 (1.mnsync")),
            None
        );
        assert_eq!(
            classify_conflict_copy(&format!("{REP_A}-00000001 1).mnsync")),
            None
        );
        assert_eq!(classify_conflict_copy("unrelated 2.mnsync"), None);
        assert_eq!(classify_conflict_copy("unrelated copy.mnsync"), None);
        assert_eq!(classify_conflict_copy("unrelated (1).mnsync"), None);

        #[cfg(target_os = "macos")]
        {
            assert!(is_dataless_flags(SF_DATALESS));
            assert!(is_dataless_flags(SF_DATALESS | 0x10));
            assert!(!is_dataless_flags(0));
            assert!(!is_dataless_flags(0x10));
        }
    }
}
