//! v0.25.0 (`REV-016.1`, `REV-029.2`, `spec.v0250`): session-side multi-brain
//! federation ([`BrainSet`]) over independent `.mnemo` files.
//!
//! Design invariants:
//! - **Zero format changes:** attach configuration is strictly session-side and
//!   is never written into any `.mnemo` file header.
//! - **One file = one trust, key, lock, and sync boundary:** each attached
//!   brain holds its own independent [`SharedMnemo`] handle and secret. There
//!   are zero cross-file transactions (deadlock-free by construction).
//! - **Graceful degradation:** a missing, unreadable, locked, key-unavailable,
//!   or auto-discovered symlinked attached brain transitions to
//!   [`AttachedStatus::Degraded`] without failing [`BrainSet`] startup or
//!   primary operations.
//! - **Calibrated embed-once federated recall (`REV-029.2`):** query text is
//!   embedded once; mismatched-embedder attached brains automatically fall back
//!   to bounded raw-BM25 saturation (`0.65 * raw / (raw + 4.0) <= 0.65`, never
//!   per-brain `s / max = 1.0`); same-embedder attached brains avoid single-hit
//!   `+epsilon` inflation and take a mild `0.90x` weight relative to primary
//!   (`1.0x`); unified `max_bytes` packing reserves a `65%` primary budget
//!   floor when primary has hits (redistributing unused primary bytes to
//!   attached brains, or `100%` to a single brain when filtered).
//! - **Strictly single-brain writes:** [`BrainSet::write_target`] routes
//!   `None` / `Some("primary")` to primary and named aliases only when attached
//!   [`AttachMode::ReadWrite`], returning [`MnemoError::ReadOnlyAttachment`]
//!   for read-only attachments.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::embed::{Embedder, EmbedderIdentity};
use crate::error::{MnemoError, Result};
use crate::keys::Secret;
use crate::memory::valid_agent_id;
use crate::shared::SharedOptions;
use crate::store::{Mnemo, RecallRequest, RecallResult, SharedMnemo};

/// Mild primary preference multiplier applied to same-embedder attached-brain
/// hits in federated recall (`primary = 1.0`, `attached = 0.90`).
pub const ATTACHED_SCORE_MULTIPLIER: f32 = 0.90;

/// Fraction (percentage) of `max_bytes` reserved as a floor for primary hits
/// when primary returns at least one hit in unfiltered federated recall.
pub const PRIMARY_BUDGET_FLOOR_PCT: usize = 65;

/// Reserved alias naming the primary project brain.
pub const PRIMARY_ALIAS: &str = "primary";

/// Access mode for an attached brain. Defaults to [`AttachMode::ReadOnly`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttachMode {
    /// Strictly read-only attachment (`:ro`, default). Writes are refused with
    /// [`MnemoError::ReadOnlyAttachment`].
    #[default]
    ReadOnly,
    /// Opt-in read-write attachment (`:rw`). Writes still require explicitly
    /// naming the attachment's alias.
    ReadWrite,
}

impl AttachMode {
    /// Short CLI/provenance label (`"ro"` or `"rw"`).
    pub fn as_str(self) -> &'static str {
        match self {
            AttachMode::ReadOnly => "ro",
            AttachMode::ReadWrite => "rw",
        }
    }
}

/// Session-side specification for one attached `.mnemo` file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachSpec {
    /// Short alias (must satisfy [`valid_agent_id`] and cannot be `"primary"`).
    pub alias: String,
    /// Expanded local filesystem path to the `.mnemo` file.
    pub path: PathBuf,
    /// Read-only (default) or explicit read-write mode.
    pub mode: AttachMode,
    /// `true` for an auto-discovered default path (such as `~/.mnemo/personal.mnemo`)
    /// which must refuse symbolic links per `RB-011.2`; `false` for explicit
    /// user-supplied `--attach` / `MNEMO_ATTACH` entries.
    pub auto_discovered: bool,
}

impl AttachSpec {
    /// Construct an [`AttachSpec`], expanding leading `~/` and normalizing
    /// `alias` to ASCII lowercase. Automatically sets `auto_discovered = true`
    /// when `alias == "personal"` and `path` is the default
    /// `~/.mnemo/personal.mnemo` path (`RB-025.3`, `RB-025.4`, `RB-025.5`).
    pub fn new(
        alias: impl Into<String>,
        path: impl Into<PathBuf>,
        mode: AttachMode,
    ) -> Result<Self> {
        let alias = alias.into().trim().to_ascii_lowercase();
        validate_alias(&alias)?;
        let raw_path = path.into();
        if raw_path.as_os_str().is_empty() {
            return Err(MnemoError::Invalid(format!(
                "attach '{alias}': path must not be empty"
            )));
        }
        let path = match raw_path.to_str() {
            Some(s) => expand_tilde(s)?,
            None => raw_path,
        };
        let auto_discovered = is_default_personal_spec(&alias, &path);
        Ok(Self {
            alias,
            path,
            mode,
            auto_discovered,
        })
    }

    /// Mark whether this spec came from auto-discovery (enforcing symlink
    /// refusal on parent directory and file per `RB-011.2`).
    pub fn with_auto_discovered(mut self, auto_discovered: bool) -> Self {
        self.auto_discovered = auto_discovered;
        self
    }

    /// Parse `<alias>:<path>[:ro|:rw]`, handling Unix paths, Windows drive-letter
    /// paths (`work:C:\Users\alice\work.mnemo`, `work:C:\Users\alice\work.mnemo:ro`,
    /// `work:C:\Users\alice\work.mnemo:rw`), leading `~/` tilde expansion,
    /// ASCII lowercase alias normalization, and default personal path
    /// auto-discovery marking.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(MnemoError::Invalid(
                "attach spec must not be empty (expected <alias>:<path>[:ro|:rw])".into(),
            ));
        }
        let Some((alias, rest)) = trimmed.split_once(':') else {
            return Err(MnemoError::Invalid(format!(
                "invalid attach spec '{trimmed}': expected <alias>:<path>[:ro|:rw]"
            )));
        };
        let alias = alias.trim().to_ascii_lowercase();
        validate_alias(&alias)?;

        let rest = rest.trim();
        let (path_raw, mode) = split_path_and_mode(rest, trimmed)?;
        let path_raw = path_raw.trim();
        if path_raw.is_empty() {
            return Err(MnemoError::Invalid(format!(
                "attach '{alias}': path must not be empty"
            )));
        }
        let path = expand_tilde(path_raw)?;
        let auto_discovered = is_default_personal_spec(&alias, &path);
        Ok(Self {
            alias,
            path,
            mode,
            auto_discovered,
        })
    }

    /// Parse a semicolon-delimited list of attach specs (the `MNEMO_ATTACH`
    /// environment variable format), rejecting duplicate aliases and duplicate
    /// canonical paths.
    pub fn parse_env_list(raw: &str) -> Result<Vec<Self>> {
        let mut specs = Vec::new();
        for part in raw.split(';') {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            specs.push(Self::parse(p)?);
        }
        Self::validate_list(&specs, None)?;
        Ok(specs)
    }

    /// Validate a list of [`AttachSpec`]s against each other and an optional
    /// primary brain path: checks alias validity, uniqueness, and canonical
    /// path uniqueness.
    pub fn validate_list(specs: &[AttachSpec], primary_path: Option<&Path>) -> Result<()> {
        let mut aliases: HashSet<String> = HashSet::new();
        let mut paths: HashSet<PathBuf> = HashSet::new();
        let primary_canon = primary_path.map(canonical_or_clean);

        for spec in specs {
            validate_alias(&spec.alias)?;
            if spec.path.as_os_str().is_empty() {
                return Err(MnemoError::Invalid(format!(
                    "attach '{}': path must not be empty",
                    spec.alias
                )));
            }
            let key = spec.alias.to_ascii_lowercase();
            if !aliases.insert(key) {
                return Err(MnemoError::Invalid(format!(
                    "duplicate attached brain alias '{}'",
                    spec.alias
                )));
            }
            let canon = canonical_or_clean(&spec.path);
            if primary_canon.as_ref().is_some_and(|p| *p == canon) {
                return Err(MnemoError::Invalid(format!(
                    "attached brain '{}' points to the same file as the primary brain ({})",
                    spec.alias,
                    spec.path.display()
                )));
            }
            if !paths.insert(canon) {
                return Err(MnemoError::Invalid(format!(
                    "attached brain '{}' points to a duplicate path ({})",
                    spec.alias,
                    spec.path.display()
                )));
            }
        }
        Ok(())
    }
}

/// Validate an attached brain alias: must satisfy [`valid_agent_id`] and must
/// not be the reserved name `"primary"` (case-insensitive).
pub fn validate_alias(alias: &str) -> Result<()> {
    if alias.is_empty() {
        return Err(MnemoError::Invalid(
            "attached brain alias must not be empty".into(),
        ));
    }
    if alias.eq_ignore_ascii_case(PRIMARY_ALIAS) {
        return Err(MnemoError::Invalid(
            "attached brain alias 'primary' is reserved for the primary project brain".into(),
        ));
    }
    if !valid_agent_id(alias) {
        return Err(MnemoError::Invalid(format!(
            "invalid attached brain alias '{alias}': must be 1..=64 ASCII letters, digits, '.', '_', or '-'"
        )));
    }
    Ok(())
}

/// Split optional trailing `:ro` / `:rw` mode suffix while preserving Windows
/// drive-letter prefixes such as `C:\Users\alice\work.mnemo`.
fn split_path_and_mode<'a>(rest: &'a str, full_raw: &str) -> Result<(&'a str, AttachMode)> {
    if let Some(prefix) = rest.strip_suffix(":ro") {
        return Ok((prefix, AttachMode::ReadOnly));
    }
    if let Some(prefix) = rest.strip_suffix(":rw") {
        return Ok((prefix, AttachMode::ReadWrite));
    }
    // Check if the caller wrote an invalid `:mode` suffix (e.g. `:wo`), while
    // never misinterpreting a Windows drive letter (`C:\...`) as a mode.
    if let Some((head, tail)) = rest.rsplit_once(':') {
        let is_windows_drive = head.len() == 1 && head.as_bytes()[0].is_ascii_alphabetic();
        if !is_windows_drive
            && !tail.is_empty()
            && !tail.contains('/')
            && !tail.contains('\\')
            && !tail.contains('.')
        {
            return Err(MnemoError::Invalid(format!(
                "unknown attach mode '{tail}' in '{full_raw}' (expected 'ro' or 'rw')"
            )));
        }
    }
    Ok((rest, AttachMode::ReadOnly))
}

/// Expand leading `~`, `~/...`, or `~\...` against `HOME` / `USERPROFILE`.
pub fn expand_tilde(raw: &str) -> Result<PathBuf> {
    if raw == "~" {
        return home_dir().ok_or_else(|| {
            MnemoError::Invalid("cannot expand '~': HOME/USERPROFILE is not set".into())
        });
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        let home = home_dir().ok_or_else(|| {
            MnemoError::Invalid(format!(
                "cannot expand '{raw}': HOME/USERPROFILE is not set"
            ))
        })?;
        return Ok(home.join(rest));
    }
    Ok(PathBuf::from(raw))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Lexically normalize `.` components and trailing slashes without following
/// symbolic links (so symlinked `~/.mnemo/personal.mnemo` still matches the
/// default path for `auto_discovered` enforcement, `RB-025.4`).
fn lexical_clean(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `true` when `alias` is `"personal"` (case-insensitive) and `path` targets
/// the default `~/.mnemo/personal.mnemo` location (not overridden via
/// `MNEMO_PERSONAL_BRAIN`).
fn is_default_personal_spec(alias: &str, path: &Path) -> bool {
    if !alias.eq_ignore_ascii_case("personal") {
        return false;
    }
    if std::env::var_os("MNEMO_PERSONAL_BRAIN")
        .filter(|v| !v.is_empty())
        .is_some()
    {
        return false;
    }
    let Some(home) = home_dir() else {
        return false;
    };
    let default_path = home.join(".mnemo").join("personal.mnemo");
    let clean_p = lexical_clean(path);
    let clean_d = lexical_clean(&default_path);
    if clean_p == clean_d {
        return true;
    }
    // On macOS, `$HOME` in tests can be `/var/folders/...` while a caller
    // passes `/private/var/folders/...`; compare the canonical home ancestor
    // (parent of `.mnemo`) without following symlinks on `.mnemo` or
    // `personal.mnemo`.
    if let (Some(p_home), Some(d_home)) = (
        clean_p.parent().and_then(|p| p.parent()),
        clean_d.parent().and_then(|p| p.parent()),
    ) {
        if let (Ok(cp), Ok(cd)) = (std::fs::canonicalize(p_home), std::fs::canonicalize(d_home)) {
            if cp == cd
                && clean_p.parent().and_then(|p| p.file_name())
                    == clean_d.parent().and_then(|p| p.file_name())
                && clean_p.file_name() == clean_d.file_name()
            {
                return true;
            }
        }
    }
    false
}

/// RB-011.2 symlink refusal for auto-discovered brain paths (e.g. default
/// `~/.mnemo/personal.mnemo`): neither the file nor its parent directory may be
/// a symbolic link.
pub fn check_auto_discovered_path(path: &Path) -> Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    for candidate in parent.into_iter().chain(std::iter::once(path)) {
        if std::fs::symlink_metadata(candidate).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(MnemoError::Invalid(format!(
                "{} is a symbolic link; an auto-discovered attached brain must be a real file in \
                 a real directory (pass an explicit --attach path to use a symlink)",
                candidate.display()
            )));
        }
    }
    Ok(())
}

fn canonical_or_clean(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn embedders_compatible(
    query_dims: Option<usize>,
    query_id: Option<&EmbedderIdentity>,
    brain_dims: Option<usize>,
    brain_id: Option<&EmbedderIdentity>,
) -> bool {
    if let (Some(qd), Some(bd)) = (query_dims, brain_dims) {
        if qd != bd {
            return false;
        }
    }
    if let (Some(qi), Some(bi)) = (query_id, brain_id) {
        return qi == bi;
    }
    true
}

/// Health and compatibility state of one attached brain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AttachedStatus {
    /// Opened cleanly and ready for federated reads (and writes if `ReadWrite`).
    Healthy {
        /// Live memory count observed when attached / last refreshed.
        memories: usize,
        /// `true` when the attached brain's embedder identity and dimensions
        /// match the primary brain (or when primary is unbound).
        embedder_compatible: bool,
        /// Access mode (`ReadOnly` or `ReadWrite`).
        mode: AttachMode,
    },
    /// Unavailable (missing, locked, bad key, or symlink-refused on
    /// auto-discovery); primary operations and healthy attachments continue.
    Degraded {
        /// Human-readable reason the attachment is degraded.
        reason: String,
        /// Configured access mode (`ReadOnly` or `ReadWrite`).
        mode: AttachMode,
    },
}

/// One attached brain slot inside a [`BrainSet`].
pub struct AttachedBrain {
    spec: AttachSpec,
    handle: Option<SharedMnemo>,
    status: AttachedStatus,
    embedder_id: Option<EmbedderIdentity>,
    dimensions: Option<usize>,
    canonical_path: Option<PathBuf>,
}

impl std::fmt::Debug for AttachedBrain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttachedBrain")
            .field("alias", &self.spec.alias)
            .field("path", &self.spec.path)
            .field("mode", &self.spec.mode)
            .field("status", &self.status)
            .finish()
    }
}

impl AttachedBrain {
    /// This attachment's session-side specification.
    pub fn spec(&self) -> &AttachSpec {
        &self.spec
    }

    /// This attachment's alias.
    pub fn alias(&self) -> &str {
        &self.spec.alias
    }

    /// This attachment's access mode (`ReadOnly` or `ReadWrite`).
    pub fn mode(&self) -> AttachMode {
        self.spec.mode
    }

    /// Current health and embedder-compatibility status.
    pub fn status(&self) -> &AttachedStatus {
        &self.status
    }

    /// `true` when this attachment is healthy and has an open [`SharedMnemo`].
    pub fn is_healthy(&self) -> bool {
        matches!(self.status, AttachedStatus::Healthy { .. }) && self.handle.is_some()
    }

    /// Borrow the underlying [`SharedMnemo`] handle if healthy.
    pub fn handle(&self) -> Option<&SharedMnemo> {
        self.handle.as_ref()
    }

    /// Mutably borrow the underlying [`SharedMnemo`] handle if healthy.
    pub fn handle_mut(&mut self) -> Option<&mut SharedMnemo> {
        self.handle.as_mut()
    }

    /// Recorded embedder identity of this attached brain, if known.
    pub fn embedder_identity(&self) -> Option<&EmbedderIdentity> {
        self.embedder_id.as_ref()
    }

    /// Vector dimensionality of this attached brain, if opened.
    pub fn dimensions(&self) -> Option<usize> {
        self.dimensions
    }
}

/// Federated recall request across a [`BrainSet`].
#[derive(Clone, Debug)]
pub struct FederatedRecallRequest {
    /// Underlying recall parameters (`query`, `text`, `keywords`, `top_k`,
    /// `visibility`, `max_bytes`, `filter`, etc.).
    pub request: RecallRequest,
    /// Optional single-brain target (`None` = primary + all healthy attached
    /// brains; `Some("primary")` = primary only; `Some(alias)` = that attached
    /// brain only, receiving 100% of `max_bytes`).
    pub brain: Option<String>,
}

impl FederatedRecallRequest {
    /// Create a federated recall request from a [`RecallRequest`].
    pub fn new(request: RecallRequest) -> Self {
        Self {
            request,
            brain: None,
        }
    }

    /// Restrict recall to a single brain (`"primary"` or an attached alias).
    pub fn brain(mut self, alias: impl Into<String>) -> Self {
        self.brain = Some(alias.into().trim().to_ascii_lowercase());
        self
    }
}

/// One hit returned by [`BrainSet::recall`], carrying brain provenance.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct FederatedHit {
    /// Underlying recall hit (memory, calibrated score, similarity).
    pub hit: RecallResult,
    /// Origin brain alias (`"primary"` or the attached brain's alias).
    pub brain: String,
    /// Access mode of the origin brain (`ReadWrite` for primary; attachment
    /// mode for attached brains).
    pub mode: AttachMode,
    /// `true` when this hit was produced via calibrated BM25 lexical fallback
    /// (e.g. embedder or dimension mismatch).
    pub lexical_fallback: bool,
}

/// Per-brain execution summary returned alongside [`FederatedRecallResult`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct BrainRecallStatus {
    /// Brain alias (`"primary"` or the attached brain's alias).
    pub alias: String,
    /// Access mode of this brain.
    pub mode: AttachMode,
    /// `true` if the brain was queried cleanly.
    pub healthy: bool,
    /// Number of hits contributed by this brain before final budget packing.
    pub hit_count: usize,
    /// `true` when this brain fell back to calibrated BM25 lexical search
    /// because its embedder identity or vector dimensions differed from the
    /// query embedding.
    pub degraded_lexical: bool,
    /// Reason this brain was unavailable or degraded during recall, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
}

/// Output of [`BrainSet::recall`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct FederatedRecallResult {
    /// Merged, calibrated, budget-packed hits in deterministic rank order.
    pub hits: Vec<FederatedHit>,
    /// Per-brain health, lexical-fallback, and contribution report.
    pub brains: Vec<BrainRecallStatus>,
    /// `true` iff at least one candidate hit was dropped by `max_bytes`.
    pub truncated: bool,
}

/// Session-side set of an optional primary [`SharedMnemo`] plus zero or more
/// independently locked attached brains.
pub struct BrainSet {
    primary: Option<SharedMnemo>,
    primary_path: Option<PathBuf>,
    primary_embedder_id: Option<EmbedderIdentity>,
    primary_dimensions: Option<usize>,
    attached: Vec<AttachedBrain>,
    embedder: Option<Arc<dyn Embedder>>,
    workspace_root: Option<PathBuf>,
}

impl std::fmt::Debug for BrainSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrainSet")
            .field("has_primary", &self.primary.is_some())
            .field("primary_path", &self.primary_path)
            .field("attached", &self.attached)
            .finish()
    }
}

enum PrimarySource<'a> {
    Owned,
    BorrowedPlain(&'a mut Mnemo),
    BorrowedShared(&'a mut SharedMnemo),
}

impl BrainSet {
    /// Create a [`BrainSet`] around an optional primary [`SharedMnemo`].
    /// Passing `None` creates an unbound-primary set that can still serve
    /// read-only operations against healthy attached brains (`REV-029.3`).
    pub fn new(mut primary: Option<SharedMnemo>) -> Result<Self> {
        let mut primary_path = None;
        let mut primary_embedder_id = None;
        let mut primary_dimensions = None;
        let mut embedder = None;
        if let Some(p) = primary.as_mut() {
            primary_path = Some(canonical_or_clean(p.path()));
            embedder = p.embedder_arc();
            let (dims, eid) = p.read(|db| Ok((db.dimensions(), db.embedder_identity()?)))?;
            primary_dimensions = Some(dims);
            primary_embedder_id = eid;
        }
        Ok(Self {
            primary,
            primary_path,
            primary_embedder_id,
            primary_dimensions,
            attached: Vec::new(),
            embedder,
            workspace_root: None,
        })
    }

    /// Set a session-level embedder used to embed query text once during
    /// federated recall (falls back to primary's or first healthy attached
    /// brain's embedder if not set here).
    pub fn set_embedder(&mut self, embedder: Arc<dyn Embedder>) {
        self.embedder = Some(embedder);
    }

    /// Attach the workspace/repository root to this [`BrainSet`], propagating
    /// it to the primary brain and all currently or subsequently attached
    /// brains so `:rw` writes enforce `union(policy.ignore, <root>/.mnemoignore)`
    /// (`REV-036.2`).
    pub fn set_workspace_root(&mut self, root: Option<PathBuf>) {
        if let Some(p) = self.primary.as_mut() {
            p.set_workspace_root(root.clone());
        }
        for a in &mut self.attached {
            if let Some(h) = a.handle.as_mut() {
                h.set_workspace_root(root.clone());
            }
        }
        self.workspace_root = root;
    }

    /// Compute the effective union-strictest [`crate::policy::PrivacyPolicy`]
    /// for writes targeting `alias` (`None` or `Some("primary")` = primary;
    /// `Some(name)` = union-strictest of primary + target `:rw` brain policy).
    pub fn effective_write_policy(
        &mut self,
        alias: Option<&str>,
    ) -> Result<crate::policy::PrivacyPolicy> {
        let mut policy = match self.primary.as_mut() {
            Some(p) => p.read(|db| db.privacy_policy())?,
            None => crate::policy::PrivacyPolicy::default(),
        };
        let normalized = alias.map(|s| s.trim().to_ascii_lowercase());
        if let Some(name) = normalized.as_deref() {
            if name != PRIMARY_ALIAS {
                let target = self.write_target(Some(name))?;
                let target_pol = target.read(|db| db.privacy_policy())?;
                policy = policy.merge_strictest(&target_pol);
            }
        }
        Ok(policy)
    }

    /// Store a memory into `alias` (primary or `:rw` attached brain), enforcing
    /// the union-strictest privacy policy of primary + target brain plus
    /// workspace `.mnemoignore` (`REV-036.2`).
    pub fn remember_in(
        &mut self,
        alias: Option<&str>,
        memory: crate::Memory,
    ) -> Result<ulid::Ulid> {
        let effective = self.effective_write_policy(alias)?;
        let target = self.write_target(alias)?;
        target.write(|db| db.remember_with_extra_policy(memory, &effective))
    }

    /// Store a keyed memory into `alias` (primary or `:rw` attached brain),
    /// enforcing the union-strictest privacy policy of primary + target brain
    /// plus workspace `.mnemoignore` (`REV-036.2`).
    pub fn remember_keyed_in(
        &mut self,
        alias: Option<&str>,
        memory: crate::Memory,
        key: &str,
    ) -> Result<(ulid::Ulid, crate::WriteOutcome)> {
        let effective = self.effective_write_policy(alias)?;
        let target = self.write_target(alias)?;
        target.write(|db| db.remember_keyed_with_extra_policy(memory, key, &effective))
    }

    /// Borrow the primary [`SharedMnemo`] handle, if bound.
    pub fn primary(&self) -> Option<&SharedMnemo> {
        self.primary.as_ref()
    }

    /// Mutably borrow the primary [`SharedMnemo`] handle, if bound.
    pub fn primary_mut(&mut self) -> Option<&mut SharedMnemo> {
        self.primary.as_mut()
    }

    /// All attached brains (both healthy and degraded), in attach order.
    pub fn attached(&self) -> &[AttachedBrain] {
        &self.attached
    }

    /// Mutably borrow all attached brains, in attach order.
    pub fn attached_mut(&mut self) -> &mut [AttachedBrain] {
        &mut self.attached
    }

    /// Look up an attached brain by alias (case-insensitive ASCII).
    pub fn attached_by_alias(&self, alias: &str) -> Option<&AttachedBrain> {
        self.attached
            .iter()
            .find(|a| a.spec.alias.eq_ignore_ascii_case(alias))
    }

    /// Mutably look up an attached brain by alias (case-insensitive ASCII).
    pub fn attached_by_alias_mut(&mut self, alias: &str) -> Option<&mut AttachedBrain> {
        self.attached
            .iter_mut()
            .find(|a| a.spec.alias.eq_ignore_ascii_case(alias))
    }

    /// Recompute `embedder_compatible` on every healthy attached brain against
    /// the current primary metadata (`RB-025.5`).
    fn refresh_attached_compatibility(&mut self) {
        let p_dims = self.primary_dimensions;
        let p_emb = self.primary_embedder_id.clone();
        for att in &mut self.attached {
            if let AttachedStatus::Healthy {
                ref mut embedder_compatible,
                ..
            } = att.status
            {
                *embedder_compatible = embedders_compatible(
                    p_dims,
                    p_emb.as_ref(),
                    att.dimensions,
                    att.embedder_id.as_ref(),
                );
            }
        }
    }

    /// Take the primary [`SharedMnemo`] handle out of this set, leaving primary
    /// unbound (`None`).
    pub fn take_primary(&mut self) -> Option<SharedMnemo> {
        self.primary_path = None;
        self.primary_dimensions = None;
        self.primary_embedder_id = None;
        let out = self.primary.take();
        self.refresh_attached_compatibility();
        out
    }

    /// Bind or replace the primary [`SharedMnemo`] handle. Rejects binding to a
    /// canonical path already held by an attached brain.
    pub fn set_primary(&mut self, mut primary: Option<SharedMnemo>) -> Result<()> {
        if let Some(ref mut p) = primary {
            let canon = canonical_or_clean(p.path());
            if self
                .attached
                .iter()
                .any(|a| a.canonical_path.as_ref().is_some_and(|ap| *ap == canon))
            {
                return Err(MnemoError::Invalid(format!(
                    "primary brain path ({}) collides with an already-attached brain",
                    p.path().display()
                )));
            }
            let (dims, emb_id) = p.read(|db| Ok((db.dimensions(), db.embedder_identity()?)))?;
            self.primary_path = Some(canon);
            self.primary_dimensions = Some(dims);
            self.primary_embedder_id = emb_id;
            self.primary = primary;
            self.refresh_attached_compatibility();
        } else {
            self.take_primary();
        }
        Ok(())
    }

    /// Borrow the query embedder registered on this set, if any.
    pub fn embedder(&self) -> Option<&Arc<dyn Embedder>> {
        self.embedder.as_ref()
    }

    /// Remove any query embedder registered on this set.
    pub fn clear_embedder(&mut self) {
        self.embedder = None;
    }

    /// Validate that `spec` does not duplicate an alias or canonical path
    /// already present in this [`BrainSet`].
    fn check_unique_spec(&self, spec: &AttachSpec) -> Result<Option<PathBuf>> {
        validate_alias(&spec.alias)?;
        if spec.path.as_os_str().is_empty() {
            return Err(MnemoError::Invalid(format!(
                "attach '{}': path must not be empty",
                spec.alias
            )));
        }
        if self
            .attached
            .iter()
            .any(|a| a.spec.alias.eq_ignore_ascii_case(&spec.alias))
        {
            return Err(MnemoError::Invalid(format!(
                "duplicate attached brain alias '{}'",
                spec.alias
            )));
        }
        // Check symlink refusal BEFORE canonicalization when auto-discovered.
        let canon = if spec.auto_discovered {
            if check_auto_discovered_path(&spec.path).is_err() {
                return Ok(None);
            }
            canonical_or_clean(&spec.path)
        } else {
            canonical_or_clean(&spec.path)
        };
        if self.primary_path.as_ref().is_some_and(|p| *p == canon) {
            return Err(MnemoError::Invalid(format!(
                "attached brain '{}' points to the same file as the primary brain ({})",
                spec.alias,
                spec.path.display()
            )));
        }
        if self
            .attached
            .iter()
            .any(|a| a.canonical_path.as_ref().is_some_and(|p| *p == canon))
        {
            return Err(MnemoError::Invalid(format!(
                "attached brain '{}' points to a duplicate path ({})",
                spec.alias,
                spec.path.display()
            )));
        }
        Ok(Some(canon))
    }

    /// Attach a brain using a secret resolver closure. Configuration errors
    /// (invalid/reserved/duplicate alias or duplicate canonical path) return
    /// `Err`; runtime errors (auto-discovered symlink refusal, missing file,
    /// unavailable key, bad passphrase, lock error) degrade the attachment
    /// cleanly to [`AttachedStatus::Degraded`] and return `Ok`.
    pub fn attach_with_resolver<F>(
        &mut self,
        spec: AttachSpec,
        resolve_secret: F,
        opts: SharedOptions,
    ) -> Result<&AttachedBrain>
    where
        F: FnOnce(&Path) -> Result<Secret>,
    {
        let canon = self.check_unique_spec(&spec)?;
        if spec.auto_discovered {
            if let Err(e) = check_auto_discovered_path(&spec.path) {
                self.attached.push(AttachedBrain {
                    status: AttachedStatus::Degraded {
                        reason: e.to_string(),
                        mode: spec.mode,
                    },
                    spec,
                    handle: None,
                    embedder_id: None,
                    dimensions: None,
                    canonical_path: None,
                });
                return Ok(self.attached.last().expect("just pushed"));
            }
        }
        if !spec.path.exists() {
            self.attached.push(AttachedBrain {
                status: AttachedStatus::Degraded {
                    reason: format!("file not found: {}", spec.path.display()),
                    mode: spec.mode,
                },
                spec,
                handle: None,
                embedder_id: None,
                dimensions: None,
                canonical_path: canon,
            });
            return Ok(self.attached.last().expect("just pushed"));
        }

        let secret = match resolve_secret(&spec.path) {
            Ok(s) => s,
            Err(e) => {
                self.attached.push(AttachedBrain {
                    status: AttachedStatus::Degraded {
                        reason: e.to_string(),
                        mode: spec.mode,
                    },
                    spec,
                    handle: None,
                    embedder_id: None,
                    dimensions: None,
                    canonical_path: canon,
                });
                return Ok(self.attached.last().expect("just pushed"));
            }
        };

        let open_res = match &secret {
            Secret::Passphrase(p) => Mnemo::open_shared(&spec.path, p.as_str(), opts),
            Secret::Key(k) => Mnemo::open_shared_with_key(&spec.path, k, opts),
        };
        let mut handle = match open_res {
            Ok(h) => h,
            Err(e) => {
                self.attached.push(AttachedBrain {
                    status: AttachedStatus::Degraded {
                        reason: e.to_string(),
                        mode: spec.mode,
                    },
                    spec,
                    handle: None,
                    embedder_id: None,
                    dimensions: None,
                    canonical_path: canon,
                });
                return Ok(self.attached.last().expect("just pushed"));
            }
        };

        if let Some(root) = self.workspace_root.clone() {
            handle.set_workspace_root(Some(root));
        }
        let probe = handle.read(|db| {
            let summary = db.stats_summary();
            let dims = db.dimensions();
            let eid = db.embedder_identity()?;
            Ok((summary.memories, dims, eid))
        });
        match probe {
            Ok((memories, dims, eid)) => {
                let compatible = embedders_compatible(
                    self.primary_dimensions,
                    self.primary_embedder_id.as_ref(),
                    Some(dims),
                    eid.as_ref(),
                );
                let canon_path = Some(canonical_or_clean(handle.path()));
                self.attached.push(AttachedBrain {
                    status: AttachedStatus::Healthy {
                        memories,
                        embedder_compatible: compatible,
                        mode: spec.mode,
                    },
                    spec,
                    handle: Some(handle),
                    embedder_id: eid,
                    dimensions: Some(dims),
                    canonical_path: canon_path,
                });
            }
            Err(e) => {
                self.attached.push(AttachedBrain {
                    status: AttachedStatus::Degraded {
                        reason: e.to_string(),
                        mode: spec.mode,
                    },
                    spec,
                    handle: None,
                    embedder_id: None,
                    dimensions: None,
                    canonical_path: canon,
                });
            }
        }
        Ok(self.attached.last().expect("just pushed"))
    }

    /// Attach a brain using a known [`Secret`] (passphrase or raw 32-byte key).
    pub fn attach_open(
        &mut self,
        spec: AttachSpec,
        secret: &Secret,
        opts: SharedOptions,
    ) -> Result<&AttachedBrain> {
        let cloned = match secret {
            Secret::Passphrase(p) => Secret::Passphrase(p.clone()),
            Secret::Key(k) => Secret::Key(k.clone()),
        };
        self.attach_with_resolver(spec, |_| Ok(cloned), opts)
    }

    /// Attach an already-opened [`SharedMnemo`] handle (useful when callers
    /// configure custom embedders or test handles directly).
    pub fn attach_handle(
        &mut self,
        spec: AttachSpec,
        mut handle: SharedMnemo,
    ) -> Result<&AttachedBrain> {
        let _canon = self.check_unique_spec(&spec)?;
        if spec.auto_discovered {
            if let Err(e) = check_auto_discovered_path(&spec.path) {
                self.attached.push(AttachedBrain {
                    status: AttachedStatus::Degraded {
                        reason: e.to_string(),
                        mode: spec.mode,
                    },
                    spec,
                    handle: None,
                    embedder_id: None,
                    dimensions: None,
                    canonical_path: None,
                });
                return Ok(self.attached.last().expect("just pushed"));
            }
        }
        let canon_path = canonical_or_clean(handle.path());
        if self.primary_path.as_ref().is_some_and(|p| *p == canon_path) {
            return Err(MnemoError::Invalid(format!(
                "attached brain '{}' points to the same file as the primary brain ({})",
                spec.alias,
                spec.path.display()
            )));
        }
        if self
            .attached
            .iter()
            .any(|a| a.canonical_path.as_ref().is_some_and(|p| *p == canon_path))
        {
            return Err(MnemoError::Invalid(format!(
                "attached brain '{}' points to a duplicate path ({})",
                spec.alias,
                spec.path.display()
            )));
        }
        if let Some(root) = self.workspace_root.clone() {
            handle.set_workspace_root(Some(root));
        }
        let probe = handle.read(|db| {
            let summary = db.stats_summary();
            let dims = db.dimensions();
            let eid = db.embedder_identity()?;
            Ok((summary.memories, dims, eid))
        });
        match probe {
            Ok((memories, dims, eid)) => {
                let compatible = embedders_compatible(
                    self.primary_dimensions,
                    self.primary_embedder_id.as_ref(),
                    Some(dims),
                    eid.as_ref(),
                );
                self.attached.push(AttachedBrain {
                    status: AttachedStatus::Healthy {
                        memories,
                        embedder_compatible: compatible,
                        mode: spec.mode,
                    },
                    spec,
                    handle: Some(handle),
                    embedder_id: eid,
                    dimensions: Some(dims),
                    canonical_path: Some(canon_path),
                });
            }
            Err(e) => {
                self.attached.push(AttachedBrain {
                    status: AttachedStatus::Degraded {
                        reason: e.to_string(),
                        mode: spec.mode,
                    },
                    spec,
                    handle: None,
                    embedder_id: None,
                    dimensions: None,
                    canonical_path: Some(canon_path),
                });
            }
        }
        Ok(self.attached.last().expect("just pushed"))
    }

    /// Resolve a strictly single-brain write target.
    ///
    /// - `None` or `Some("primary")` routes to the primary brain (returning an
    ///   actionable error if primary is unbound).
    /// - `Some(alias)` routes to that attached brain ONLY when attached in
    ///   [`AttachMode::ReadWrite`] mode, returning
    ///   [`MnemoError::ReadOnlyAttachment`] for read-only attachments.
    /// - Never falls back implicitly between brains.
    pub fn write_target(&mut self, alias: Option<&str>) -> Result<&mut SharedMnemo> {
        let normalized = alias.map(|s| s.trim().to_ascii_lowercase());
        match normalized.as_deref() {
            None | Some(PRIMARY_ALIAS) => self.primary.as_mut().ok_or_else(|| {
                MnemoError::Invalid(
                    "no primary project brain is bound; open a project brain or target an explicit \
                     read-write (:rw) attached brain"
                        .into(),
                )
            }),
            Some(name) => {
                let found = self
                    .attached
                    .iter_mut()
                    .find(|a| a.spec.alias.eq_ignore_ascii_case(name))
                    .ok_or_else(|| {
                        MnemoError::Invalid(format!("unknown attached brain '{name}'"))
                    })?;
                if found.spec.mode == AttachMode::ReadOnly {
                    return Err(MnemoError::ReadOnlyAttachment {
                        alias: found.spec.alias.clone(),
                    });
                }
                match (&found.status, found.handle.as_mut()) {
                    (_, Some(handle)) => Ok(handle),
                    (AttachedStatus::Degraded { reason, .. }, None) => Err(MnemoError::Invalid(
                        format!("attached brain '{name}' is unavailable: {reason}"),
                    )),
                    (_, None) => Err(MnemoError::Invalid(format!(
                        "attached brain '{name}' has no open handle"
                    ))),
                }
            }
        }
    }

    /// Pick the single embedder to use for embed-once query embedding:
    /// explicit [`BrainSet::set_embedder`], else primary's embedder, else the
    /// first healthy attached brain's embedder.
    fn query_embedder(&self) -> Option<Arc<dyn Embedder>> {
        if let Some(e) = &self.embedder {
            return Some(Arc::clone(e));
        }
        if let Some(p) = &self.primary {
            if let Some(e) = p.embedder_arc() {
                return Some(e);
            }
        }
        for a in &self.attached {
            if let Some(h) = &a.handle {
                if let Some(e) = h.embedder_arc() {
                    return Some(e);
                }
            }
        }
        None
    }

    /// Calibrated, embed-once federated recall across primary + healthy
    /// attached brains (`REV-029.2`).
    pub fn recall(&mut self, req: &FederatedRecallRequest) -> Result<FederatedRecallResult> {
        self.recall_inner(PrimarySource::Owned, req)
    }

    /// Run [`Self::recall`] using a borrowed exclusive [`Mnemo`] handle as the
    /// primary brain (used by `--exclusive` MCP servers).
    pub fn recall_with_primary_mut(
        &mut self,
        primary: &mut Mnemo,
        req: &FederatedRecallRequest,
    ) -> Result<FederatedRecallResult> {
        self.recall_inner(PrimarySource::BorrowedPlain(primary), req)
    }

    /// Run [`Self::recall`] using a borrowed [`SharedMnemo`] handle as the
    /// primary brain without taking ownership of the handle (`RB-025.2`).
    ///
    /// Reads primary's dimensions, embedder identity, and recall hits inside a
    /// single `primary.read(...)` lock window so a transient lock timeout never
    /// drops or unbinds the caller's handle.
    pub fn recall_with_primary_shared(
        &mut self,
        primary: &mut SharedMnemo,
        req: &FederatedRecallRequest,
    ) -> Result<FederatedRecallResult> {
        self.recall_inner(PrimarySource::BorrowedShared(primary), req)
    }

    fn recall_inner(
        &mut self,
        primary_src: PrimarySource<'_>,
        req: &FederatedRecallRequest,
    ) -> Result<FederatedRecallResult> {
        // Normalize & validate explicit brain filter up front (`RB-025.5`).
        let filter_brain: Option<String> =
            req.brain.as_deref().map(|s| s.trim().to_ascii_lowercase());
        if let Some(filter_alias) = filter_brain.as_deref() {
            if filter_alias != PRIMARY_ALIAS
                && !self
                    .attached
                    .iter()
                    .any(|a| a.spec.alias.eq_ignore_ascii_case(filter_alias))
            {
                return Err(MnemoError::Invalid(format!(
                    "unknown attached brain '{filter_alias}'"
                )));
            }
        }

        // 1. Embed query text ONCE if no explicit query vector was supplied.
        let mut query_vec = req.request.query.clone();
        let mut query_embedder_id: Option<EmbedderIdentity> = None;
        if query_vec.is_empty() {
            if let Some(text) = req
                .request
                .text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(emb) = self.query_embedder() {
                    let mut vs = emb.embed_query(&[text])?;
                    if let Some(v) = vs.pop() {
                        query_vec = v;
                        query_embedder_id = Some(emb.identity());
                    }
                }
            }
        } else {
            // RB-025.3: prefer the explicitly registered `self.embedder`
            // identity when the caller's vector matches its dimensions so
            // same-dim cross-embedder attached brains trigger calibrated BM25
            // fallback even when primary is unbound or has no stored embedder.
            if let Some(emb) = self.embedder.as_ref() {
                let eid = emb.identity();
                if eid.dimensions == query_vec.len() {
                    query_embedder_id = Some(eid);
                }
            }
            if query_embedder_id.is_none() {
                if let Some(eid) = &self.primary_embedder_id {
                    if self.primary_dimensions == Some(query_vec.len()) {
                        query_embedder_id = Some(eid.clone());
                    }
                }
            }
        }
        let query_dims = (!query_vec.is_empty()).then_some(query_vec.len());

        let want_primary = filter_brain.is_none() || filter_brain.as_deref() == Some(PRIMARY_ALIAS);
        let top_k = req.request.top_k;

        struct RankedCandidate {
            hit: FederatedHit,
            is_attached: bool,
            attach_order: usize,
        }

        let mut candidates: Vec<RankedCandidate> = Vec::new();
        let mut brain_statuses: Vec<BrainRecallStatus> = Vec::new();
        let mut active_primary_dims = self.primary_dimensions;
        let mut active_primary_emb = self.primary_embedder_id.clone();

        // 2. Query primary brain (if requested).
        if want_primary {
            match primary_src {
                PrimarySource::BorrowedPlain(primary_db) => {
                    let p_dims = Some(primary_db.dimensions());
                    let p_emb = primary_db.embedder_identity().ok().flatten();
                    active_primary_dims = p_dims;
                    active_primary_emb = p_emb.clone();
                    if query_embedder_id.is_none() && query_dims == p_dims {
                        query_embedder_id = p_emb.clone();
                    }
                    let compatible = !query_vec.is_empty()
                        && embedders_compatible(
                            query_dims,
                            query_embedder_id.as_ref(),
                            p_dims,
                            p_emb.as_ref(),
                        );
                    let mut sub = req.request.clone();
                    sub.max_bytes = None;
                    let (hits, lexical_fallback) = if compatible {
                        sub.query = query_vec.clone();
                        (primary_db.recall(&sub)?, false)
                    } else {
                        (primary_db.recall_calibrated_bm25(&sub)?, true)
                    };
                    let hit_count = hits.len();
                    for h in hits {
                        candidates.push(RankedCandidate {
                            hit: FederatedHit {
                                hit: h,
                                brain: PRIMARY_ALIAS.to_string(),
                                mode: AttachMode::ReadWrite,
                                lexical_fallback,
                            },
                            is_attached: false,
                            attach_order: 0,
                        });
                    }
                    brain_statuses.push(BrainRecallStatus {
                        alias: PRIMARY_ALIAS.to_string(),
                        mode: AttachMode::ReadWrite,
                        healthy: true,
                        hit_count,
                        degraded_lexical: lexical_fallback,
                        degraded_reason: None,
                    });
                }
                PrimarySource::BorrowedShared(primary_shared) => {
                    let qvec_ref = &query_vec;
                    let qemb_ref = query_embedder_id.as_ref();
                    let base_req = &req.request;
                    let (hits, lexical_fallback, p_dims, p_emb) = primary_shared.read(|db| {
                        let p_dims = Some(db.dimensions());
                        let p_emb = db.embedder_identity()?;
                        let eff_qemb = qemb_ref.or_else(|| {
                            if query_dims == p_dims {
                                p_emb.as_ref()
                            } else {
                                None
                            }
                        });
                        let compatible = !qvec_ref.is_empty()
                            && embedders_compatible(query_dims, eff_qemb, p_dims, p_emb.as_ref());
                        let mut sub = base_req.clone();
                        sub.max_bytes = None;
                        let (hits, lexical_fallback) = if compatible {
                            sub.query = qvec_ref.clone();
                            (db.recall(&sub)?, false)
                        } else {
                            (db.recall_calibrated_bm25(&sub)?, true)
                        };
                        Ok((hits, lexical_fallback, p_dims, p_emb))
                    })?;
                    active_primary_dims = p_dims;
                    active_primary_emb = p_emb.clone();
                    if query_embedder_id.is_none() && query_dims == p_dims {
                        query_embedder_id = p_emb;
                    }
                    let hit_count = hits.len();
                    for h in hits {
                        candidates.push(RankedCandidate {
                            hit: FederatedHit {
                                hit: h,
                                brain: PRIMARY_ALIAS.to_string(),
                                mode: AttachMode::ReadWrite,
                                lexical_fallback,
                            },
                            is_attached: false,
                            attach_order: 0,
                        });
                    }
                    brain_statuses.push(BrainRecallStatus {
                        alias: PRIMARY_ALIAS.to_string(),
                        mode: AttachMode::ReadWrite,
                        healthy: true,
                        hit_count,
                        degraded_lexical: lexical_fallback,
                        degraded_reason: None,
                    });
                }
                PrimarySource::Owned => match self.primary.as_mut() {
                    Some(primary) => {
                        let compatible = !query_vec.is_empty()
                            && embedders_compatible(
                                query_dims,
                                query_embedder_id.as_ref(),
                                self.primary_dimensions,
                                self.primary_embedder_id.as_ref(),
                            );
                        let mut sub = req.request.clone();
                        sub.max_bytes = None;
                        let (hits, lexical_fallback) = if compatible {
                            sub.query = query_vec.clone();
                            (primary.read(|db| db.recall(&sub))?, false)
                        } else {
                            (primary.read(|db| db.recall_calibrated_bm25(&sub))?, true)
                        };
                        let hit_count = hits.len();
                        for h in hits {
                            candidates.push(RankedCandidate {
                                hit: FederatedHit {
                                    hit: h,
                                    brain: PRIMARY_ALIAS.to_string(),
                                    mode: AttachMode::ReadWrite,
                                    lexical_fallback,
                                },
                                is_attached: false,
                                attach_order: 0,
                            });
                        }
                        brain_statuses.push(BrainRecallStatus {
                            alias: PRIMARY_ALIAS.to_string(),
                            mode: AttachMode::ReadWrite,
                            healthy: true,
                            hit_count,
                            degraded_lexical: lexical_fallback,
                            degraded_reason: None,
                        });
                    }
                    None => {
                        if filter_brain.as_deref() == Some(PRIMARY_ALIAS) {
                            return Err(MnemoError::Invalid(
                                "no primary project brain is bound".into(),
                            ));
                        }
                        brain_statuses.push(BrainRecallStatus {
                            alias: PRIMARY_ALIAS.to_string(),
                            mode: AttachMode::ReadWrite,
                            healthy: false,
                            hit_count: 0,
                            degraded_lexical: false,
                            degraded_reason: Some("unbound".into()),
                        });
                    }
                },
            }
        }

        // 3. Query attached brains (each independently locked, graceful degradation).
        for (idx, att) in self.attached.iter_mut().enumerate() {
            if let Some(filter_alias) = filter_brain.as_deref() {
                if !att.spec.alias.eq_ignore_ascii_case(filter_alias) {
                    continue;
                }
            }
            let alias = att.spec.alias.clone();
            let mode = att.spec.mode;
            let Some(handle) = att.handle.as_mut() else {
                let reason = match &att.status {
                    AttachedStatus::Degraded { reason, .. } => reason.clone(),
                    AttachedStatus::Healthy { .. } => "handle unavailable".into(),
                };
                brain_statuses.push(BrainRecallStatus {
                    alias,
                    mode,
                    healthy: false,
                    hit_count: 0,
                    degraded_lexical: false,
                    degraded_reason: Some(reason),
                });
                continue;
            };

            let compatible = !query_vec.is_empty()
                && embedders_compatible(
                    query_dims,
                    query_embedder_id.as_ref(),
                    att.dimensions,
                    att.embedder_id.as_ref(),
                );
            let mut sub = req.request.clone();
            sub.max_bytes = None;
            if mode == AttachMode::ReadOnly {
                // Strictly read-only: never accumulate access-stat deltas on `:ro`.
                sub.track_access = false;
            }

            let res = if compatible {
                sub.query = query_vec.clone();
                handle
                    .read(|db| {
                        let hits = db.recall_attached_calibrated(&sub)?;
                        let memories = db.stats_summary().memories;
                        Ok((hits, memories))
                    })
                    .map(|(mut hits, memories)| {
                        // Mild primary preference: primary = 1.0x, attached = 0.90x.
                        for h in &mut hits {
                            h.score *= ATTACHED_SCORE_MULTIPLIER;
                        }
                        (hits, false, memories)
                    })
            } else {
                handle
                    .read(|db| {
                        let hits = db.recall_calibrated_bm25(&sub)?;
                        let memories = db.stats_summary().memories;
                        Ok((hits, memories))
                    })
                    .map(|(hits, memories)| (hits, true, memories))
            };

            match res {
                Ok((hits, lexical_fallback, memories)) => {
                    // RB-025.5: clear sticky Degraded status after a transient
                    // lock/read error recovers cleanly on a subsequent recall.
                    let emb_compat = embedders_compatible(
                        active_primary_dims,
                        active_primary_emb.as_ref(),
                        att.dimensions,
                        att.embedder_id.as_ref(),
                    );
                    att.status = AttachedStatus::Healthy {
                        memories,
                        embedder_compatible: emb_compat,
                        mode,
                    };
                    let hit_count = hits.len();
                    for h in hits {
                        candidates.push(RankedCandidate {
                            hit: FederatedHit {
                                hit: h,
                                brain: alias.clone(),
                                mode,
                                lexical_fallback,
                            },
                            is_attached: true,
                            attach_order: idx + 1,
                        });
                    }
                    brain_statuses.push(BrainRecallStatus {
                        alias,
                        mode,
                        healthy: true,
                        hit_count,
                        degraded_lexical: lexical_fallback,
                        degraded_reason: None,
                    });
                }
                Err(e) => {
                    let reason = e.to_string();
                    att.status = AttachedStatus::Degraded {
                        reason: reason.clone(),
                        mode,
                    };
                    brain_statuses.push(BrainRecallStatus {
                        alias,
                        mode,
                        healthy: false,
                        hit_count: 0,
                        degraded_lexical: false,
                        degraded_reason: Some(reason),
                    });
                }
            }
        }

        // 4. Deterministic merge sort: score desc, primary before attached,
        //    attach order asc, memory ULID asc.
        let cmp_candidates = |a: &RankedCandidate, b: &RankedCandidate| {
            b.hit
                .hit
                .score
                .total_cmp(&a.hit.hit.score)
                .then_with(|| a.is_attached.cmp(&b.is_attached))
                .then_with(|| a.attach_order.cmp(&b.attach_order))
                .then_with(|| a.hit.hit.memory.id.cmp(&b.hit.hit.memory.id))
        };
        candidates.sort_by(cmp_candidates);

        // 5. Unified `max_bytes` budget packing + `top_k` cap with a 65%
        //    primary budget floor when primary has hits and no single-brain
        //    filter is active.
        let primary_has_hits = candidates.iter().any(|c| !c.is_attached);
        let (hits, truncated) = match req.request.max_bytes {
            None => {
                candidates.truncate(top_k);
                (candidates.into_iter().map(|c| c.hit).collect(), false)
            }
            Some(budget) if filter_brain.is_some() || !primary_has_hits => {
                let mut selected = Vec::with_capacity(top_k.min(candidates.len()));
                let mut used = 0usize;
                let mut truncated = false;
                for c in candidates {
                    if selected.len() >= top_k {
                        break;
                    }
                    let w = c.hit.hit.memory.content.len();
                    if selected.is_empty() || used.saturating_add(w) <= budget {
                        used = used.saturating_add(w);
                        selected.push(c.hit);
                    } else {
                        truncated = true;
                    }
                }
                (selected, truncated)
            }
            Some(budget) => {
                let primary_floor = budget.saturating_mul(PRIMARY_BUDGET_FLOOR_PCT) / 100;
                let mut chosen = vec![false; candidates.len()];
                let mut selected_count = 0usize;
                let mut primary_used = 0usize;

                // Phase A: reserve up to `primary_floor` bytes for primary hits
                // (always keeping at least the top primary hit if it fits in
                // the total budget, or if it is the global #1 hit).
                for (i, c) in candidates.iter().enumerate() {
                    if c.is_attached || selected_count >= top_k {
                        continue;
                    }
                    let w = c.hit.hit.memory.content.len();
                    let fits_floor = primary_used.saturating_add(w) <= primary_floor;
                    let first_primary_fits_total = selected_count == 0 && (w <= budget || i == 0);
                    if fits_floor || first_primary_fits_total {
                        chosen[i] = true;
                        selected_count += 1;
                        primary_used = primary_used.saturating_add(w);
                    }
                }

                // Phase B: redistribute all remaining bytes (including any
                // unused portion of the 65% primary floor) across remaining
                // primary + attached candidates in global deterministic order.
                let mut remaining_budget = budget.saturating_sub(primary_used);
                let mut truncated = false;
                for (i, c) in candidates.iter().enumerate() {
                    if chosen[i] {
                        continue;
                    }
                    if selected_count >= top_k {
                        break;
                    }
                    let w = c.hit.hit.memory.content.len();
                    if selected_count == 0 || w <= remaining_budget {
                        chosen[i] = true;
                        selected_count += 1;
                        remaining_budget = remaining_budget.saturating_sub(w);
                    } else {
                        truncated = true;
                    }
                }

                let hits = candidates
                    .into_iter()
                    .enumerate()
                    .filter_map(|(i, c)| chosen[i].then_some(c.hit))
                    .collect();
                (hits, truncated)
            }
        };

        Ok(FederatedRecallResult {
            hits,
            brains: brain_statuses,
            truncated,
        })
    }

    /// v0.26.0 (`spec.v0260` rev 2): strictly read-only federated `why` across
    /// primary + healthy attached brains, tagging every entry with its source
    /// brain alias and attach mode. Never mutates any brain.
    pub fn why(
        &mut self,
        opts: &crate::provenance::WhyOptions,
    ) -> Result<crate::provenance::WhyReport> {
        self.why_inner(PrimarySource::Owned, opts)
    }

    /// Run [`Self::why`] using a borrowed [`SharedMnemo`] handle as primary
    /// (for shared MCP servers without moving the primary handle).
    pub fn why_with_primary_shared(
        &mut self,
        primary: &mut SharedMnemo,
        opts: &crate::provenance::WhyOptions,
    ) -> Result<crate::provenance::WhyReport> {
        self.why_inner(PrimarySource::BorrowedShared(primary), opts)
    }

    /// Run [`Self::why`] using a borrowed exclusive [`Mnemo`] handle as primary.
    pub fn why_with_primary_mut(
        &mut self,
        primary: &mut Mnemo,
        opts: &crate::provenance::WhyOptions,
    ) -> Result<crate::provenance::WhyReport> {
        self.why_inner(PrimarySource::BorrowedPlain(primary), opts)
    }

    fn why_inner(
        &mut self,
        primary_src: PrimarySource<'_>,
        opts: &crate::provenance::WhyOptions,
    ) -> Result<crate::provenance::WhyReport> {
        if let Some(raw) = opts.agent_id.as_deref() {
            if raw.trim().is_empty() {
                return Err(MnemoError::Invalid(
                    "why: agent_id must not be empty or whitespace".into(),
                ));
            }
        }
        let brain_filter = opts
            .brain
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));
        let only_primary = brain_filter.is_some_and(|b| b.eq_ignore_ascii_case(PRIMARY_ALIAS));
        let target_attached = brain_filter.filter(|b| !b.eq_ignore_ascii_case(PRIMARY_ALIAS));

        // Validate explicit attached alias before running queries.
        if let Some(alias) = target_attached {
            if !self
                .attached
                .iter()
                .any(|a| a.spec.alias.eq_ignore_ascii_case(alias))
            {
                return Err(MnemoError::Invalid(format!(
                    "why: unknown attached brain '{alias}'"
                )));
            }
        }

        let has_primary = match &primary_src {
            PrimarySource::Owned => self.primary.is_some(),
            PrimarySource::BorrowedShared(_) | PrimarySource::BorrowedPlain(_) => true,
        };
        if only_primary && !has_primary {
            return Err(MnemoError::Invalid(
                "why: primary brain is unbound (pass an attached brain alias or omit `brain`)"
                    .into(),
            ));
        }

        let mut merged = if target_attached.is_some() {
            empty_why_report(opts)
        } else {
            match primary_src {
                PrimarySource::Owned => {
                    if let Some(p) = self.primary.as_mut() {
                        let mut rep = p.why(opts)?;
                        tag_why_report(&mut rep, PRIMARY_ALIAS, "rw");
                        rep
                    } else {
                        empty_why_report(opts)
                    }
                }
                PrimarySource::BorrowedShared(p) => {
                    let mut rep = p.why(opts)?;
                    tag_why_report(&mut rep, PRIMARY_ALIAS, "rw");
                    rep
                }
                PrimarySource::BorrowedPlain(p) => {
                    let mut rep = p.why(opts)?;
                    tag_why_report(&mut rep, PRIMARY_ALIAS, "rw");
                    rep
                }
            }
        };

        // Query healthy attached brains read-only (never using primary's workdir
        // and NEVER merging external coordination tasks/findings/open_questions
        // into the primary project's coordination sections — RB-026.3).
        let mut att_opts = opts.clone();
        att_opts.workdir = None;
        att_opts.brain = None;
        let mut queried_attached = false;
        if !only_primary {
            for att in &mut self.attached {
                if let Some(wanted) = target_attached {
                    if !att.spec.alias.eq_ignore_ascii_case(wanted) {
                        continue;
                    }
                }
                queried_attached = true;
                let alias = att.spec.alias.clone();
                let mode = att.spec.mode.as_str().to_string();
                if !att.is_healthy() {
                    let why = match &att.status {
                        AttachedStatus::Degraded { reason, .. } => reason.clone(),
                        _ => "unavailable".to_string(),
                    };
                    merged.degraded.push(format!("{alias}: {why}"));
                    continue;
                }
                let Some(handle) = att.handle.as_mut() else {
                    merged.degraded.push(format!("{alias}: unavailable"));
                    continue;
                };
                match handle.why(&att_opts) {
                    Ok(mut sub) => {
                        tag_why_report(&mut sub, &alias, &mode);
                        merged.facts.extend(sub.facts);
                        merged.unconfirmed.extend(sub.unconfirmed);
                        merged.hypotheses.extend(sub.hypotheses);
                        merged.history.extend(sub.history);
                    }
                    Err(e) => {
                        merged.degraded.push(format!("{alias}: {e}"));
                    }
                }
            }
        }

        // RB-026.3: primary entries ALWAYS sort ahead of attached entries within
        // every bucket so primary decisions are never truncated out of budget by
        // newer external `:ro` notes.
        let is_primary =
            |e: &crate::provenance::WhyEntry| e.brain.as_deref() == Some(PRIMARY_ALIAS);
        merged.facts.sort_by(|a, b| {
            is_primary(b)
                .cmp(&is_primary(a))
                .then(b.created_at.cmp(&a.created_at))
                .then(a.id.cmp(&b.id))
        });
        merged.unconfirmed.sort_by(|a, b| {
            is_primary(b)
                .cmp(&is_primary(a))
                .then(b.created_at.cmp(&a.created_at))
                .then(a.id.cmp(&b.id))
        });
        merged.hypotheses.sort_by(|a, b| {
            is_primary(b)
                .cmp(&is_primary(a))
                .then(b.created_at.cmp(&a.created_at))
                .then(a.id.cmp(&b.id))
        });
        merged.history.sort_by(|a, b| {
            is_primary(b)
                .cmp(&is_primary(a))
                .then(a.created_at.cmp(&b.created_at))
                .then(a.id.cmp(&b.id))
        });

        merged.federated = !only_primary && (queried_attached || !has_primary);
        merged.refresh_status();
        let (_, truncated) = merged.render_text(opts.budget_bytes);
        merged.truncated = truncated;
        Ok(merged)
    }
}

fn tag_why_report(rep: &mut crate::provenance::WhyReport, alias: &str, mode: &str) {
    for bucket in [
        &mut rep.facts,
        &mut rep.unconfirmed,
        &mut rep.hypotheses,
        &mut rep.history,
    ] {
        for e in bucket.iter_mut() {
            e.brain = Some(alias.to_string());
            e.brain_mode = Some(mode.to_string());
        }
    }
}

fn empty_why_report(opts: &crate::provenance::WhyOptions) -> crate::provenance::WhyReport {
    let mut rep = crate::provenance::WhyReport {
        target: opts.target.trim().to_string(),
        as_of: opts.as_of,
        between: opts.between,
        status: String::new(),
        status_badge: String::new(),
        facts: Vec::new(),
        unconfirmed: Vec::new(),
        hypotheses: Vec::new(),
        history: Vec::new(),
        related_tasks: Vec::new(),
        related_findings: Vec::new(),
        open_questions: Vec::new(),
        federated: false,
        degraded: Vec::new(),
        truncated: false,
    };
    rep.refresh_status();
    rep
}
