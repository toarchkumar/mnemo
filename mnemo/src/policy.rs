//! v0.28.0 (`REV-034.2`, `REV-036.2`): Inside-brain enforceable privacy policy
//! (`_mnemo.kind = "policy"`, key `"policy.privacy"`), root-only `.mnemoignore`
//! evaluation, symlink & `..` path containment, and PreToolUse `protect.read_only`
//! glob matching.
//!
//! Zero external regex dependency — every matcher is pure linear-time Rust so
//! mobile Swift/Android and desktop builds stay lean and ReDoS-free.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{MnemoError, Result};
use crate::redact;

/// Reserved `_mnemo.kind` value for inside-brain policy records.
pub const MNEMO_META_KIND_POLICY: &str = "policy";
/// Canonical key of the inside-brain privacy policy record.
pub const POLICY_PRIVACY_KEY: &str = "policy.privacy";
/// Reserved key prefix blocked from normal `remember`/`update`/`delete`/`commit_deltas`.
pub const POLICY_KEY_PREFIX: &str = "policy.";

/// Maximum number of custom literal/glob patterns permitted in a policy.
pub const POLICY_MAX_PATTERNS: usize = 32;
/// Maximum byte length of a single custom literal/glob pattern.
pub const POLICY_MAX_PATTERN_BYTES: usize = 256;
/// Maximum number of glob rules in `ignore` or `protect_read_only`.
pub const POLICY_MAX_GLOBS: usize = 128;

/// Enforcement mode for a detector class (`Off < Redact < Reject`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PolicyMode {
    /// Do not enforce this class (backward-compatible default on brains without `policy.privacy`).
    #[default]
    Off,
    /// Replace matched spans with `[redacted: <class>]` before storing.
    Redact,
    /// Hard-block the write with an error naming matched class(es) ONLY (never echoing matched text).
    Reject,
}

impl PolicyMode {
    /// Parse `"off"`, `"redact"`, or `"reject"` (case-insensitive).
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "redact" => Ok(Self::Redact),
            "reject" => Ok(Self::Reject),
            other => Err(MnemoError::Invalid(format!(
                "invalid policy mode '{other}': expected off, redact, or reject"
            ))),
        }
    }

    /// Lowercase canonical label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Redact => "redact",
            Self::Reject => "reject",
        }
    }
}

/// Built-in ergonomic privacy policy presets (`mnemo policy set --preset <name>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyPreset {
    /// Reject developer secrets only; PII off.
    SecretsOnly,
    /// Reject developer secrets & PII + protect `taxes/**` and `.env*` read-only + ignore `taxes/**` and `.env*`.
    PersonalFinance,
    /// Reject developer secrets, PII, and custom patterns + protect `.env*`, `secrets/**`, `legal/**`, `taxes/**`.
    Strict,
}

impl PolicyPreset {
    /// Parse preset name.
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "secrets-only" | "secrets" => Ok(Self::SecretsOnly),
            "personal-finance" | "finance" => Ok(Self::PersonalFinance),
            "strict" => Ok(Self::Strict),
            other => Err(MnemoError::Invalid(format!(
                "unknown policy preset '{other}': expected secrets-only, personal-finance, or strict"
            ))),
        }
    }

    /// Build the preset [`PrivacyPolicy`].
    pub fn build(self) -> PrivacyPolicy {
        match self {
            Self::SecretsOnly => PrivacyPolicy {
                secrets: PolicyMode::Reject,
                pii: PolicyMode::Off,
                custom_mode: PolicyMode::Off,
                custom_patterns: Vec::new(),
                ignore: vec![".env".into(), ".env.*".into()],
                protect_read_only: vec![".env".into(), ".env.*".into()],
            },
            Self::PersonalFinance => PrivacyPolicy {
                secrets: PolicyMode::Reject,
                pii: PolicyMode::Reject,
                custom_mode: PolicyMode::Reject,
                custom_patterns: Vec::new(),
                ignore: vec![".env".into(), ".env.*".into(), "taxes/**".into()],
                protect_read_only: vec![".env".into(), ".env.*".into(), "taxes/**".into()],
            },
            Self::Strict => PrivacyPolicy {
                secrets: PolicyMode::Reject,
                pii: PolicyMode::Reject,
                custom_mode: PolicyMode::Reject,
                custom_patterns: Vec::new(),
                ignore: vec![
                    ".env".into(),
                    ".env.*".into(),
                    "legal/**".into(),
                    "secrets/**".into(),
                    "taxes/**".into(),
                ],
                protect_read_only: vec![
                    ".env".into(),
                    ".env.*".into(),
                    "legal/**".into(),
                    "secrets/**".into(),
                    "taxes/**".into(),
                ],
            },
        }
    }
}

/// Inside-brain enforceable privacy policy (`policy.privacy`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacyPolicy {
    /// Enforcement mode for the 8 built-in developer secret shapes.
    #[serde(default)]
    pub secrets: PolicyMode,
    /// Enforcement mode for precision-first PII classes (SSN, EIN, credit cards, ABA routing).
    #[serde(default)]
    pub pii: PolicyMode,
    /// Enforcement mode for `custom_patterns`.
    #[serde(default)]
    pub custom_mode: PolicyMode,
    /// Bounded custom literal/glob patterns (`<= 32` entries, `<= 256` bytes each).
    #[serde(default)]
    pub custom_patterns: Vec<String>,
    /// Inside-brain gitignore-style path globs ignored across import, hooks, and `--ref` checks.
    #[serde(default)]
    pub ignore: Vec<String>,
    /// Opt-in read-only file-mutation path globs enforced via hard-deny in `PreToolUse`.
    #[serde(default)]
    pub protect_read_only: Vec<String>,
}

/// Outcome of scanning text against a [`PrivacyPolicy`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyTextOutcome {
    /// Potentially redacted text (unchanged if clean or if every hit was `Off`).
    pub text: String,
    /// Classes matched under `Reject` mode (non-empty => write MUST be rejected!).
    pub rejected_classes: Vec<&'static str>,
    /// Classes redacted under `Redact` mode.
    pub redacted_classes: Vec<&'static str>,
    /// Total spans redacted.
    pub redacted_count: usize,
}

impl PrivacyPolicy {
    /// Whether this policy has zero active enforcement rules (equivalent to a
    /// legacy brain without `policy.privacy`).
    pub fn is_empty(&self) -> bool {
        self.secrets == PolicyMode::Off
            && self.pii == PolicyMode::Off
            && self.custom_mode == PolicyMode::Off
            && self.custom_patterns.is_empty()
            && self.ignore.is_empty()
            && self.protect_read_only.is_empty()
    }

    /// Normalize (trim, dedupe, sort) and validate policy caps.
    pub fn normalized_and_validated(mut self) -> Result<Self> {
        self.custom_patterns = normalize_rule_list(
            self.custom_patterns,
            POLICY_MAX_PATTERNS,
            POLICY_MAX_PATTERN_BYTES,
            "custom_patterns",
        )?;
        self.ignore = normalize_rule_list(
            self.ignore,
            POLICY_MAX_GLOBS,
            POLICY_MAX_PATTERN_BYTES,
            "ignore",
        )?;
        self.protect_read_only = normalize_rule_list(
            self.protect_read_only,
            POLICY_MAX_GLOBS,
            POLICY_MAX_PATTERN_BYTES,
            "protect_read_only",
        )?;
        // Negation globs (`!foo`) are rejected in inside-brain ignore/protect rules
        // so brain rules stay strictly additive and monotonic.
        for g in &self.ignore {
            if g.starts_with('!') {
                return Err(MnemoError::Invalid(
                    "policy.privacy ignore rules cannot start with '!' (negation is only allowed inside workspace .mnemoignore)".into(),
                ));
            }
        }
        for g in &self.protect_read_only {
            if g.starts_with('!') {
                return Err(MnemoError::Invalid(
                    "policy.privacy protect_read_only rules cannot start with '!'".into(),
                ));
            }
        }
        Ok(self)
    }

    /// Fail-closed union of two policies: strictest mode (`Reject > Redact > Off`)
    /// for every class, plus sorted deduplicated union of all patterns and globs.
    pub fn merge_strictest(&self, other: &Self) -> Self {
        let union = |a: &[String], b: &[String], cap: usize| -> Vec<String> {
            let mut set: BTreeSet<String> = BTreeSet::new();
            for x in a.iter().chain(b.iter()) {
                let t = x.trim();
                if !t.is_empty() {
                    set.insert(t.to_string());
                }
            }
            set.into_iter().take(cap).collect()
        };
        Self {
            secrets: self.secrets.max(other.secrets),
            pii: self.pii.max(other.pii),
            custom_mode: self.custom_mode.max(other.custom_mode),
            custom_patterns: union(
                &self.custom_patterns,
                &other.custom_patterns,
                POLICY_MAX_PATTERNS,
            ),
            ignore: union(&self.ignore, &other.ignore, POLICY_MAX_GLOBS),
            protect_read_only: union(
                &self.protect_read_only,
                &other.protect_read_only,
                POLICY_MAX_GLOBS,
            ),
        }
    }

    /// Returns `true` iff transitioning from `self` to `next` weakens any mode
    /// or removes any existing custom pattern, ignore glob, or protect_read_only glob.
    pub fn is_weakened_by(&self, next: &Self) -> bool {
        if next.secrets < self.secrets || next.pii < self.pii || next.custom_mode < self.custom_mode
        {
            return true;
        }
        if self
            .custom_patterns
            .iter()
            .any(|p| !next.custom_patterns.iter().any(|q| q == p))
        {
            return true;
        }
        if self
            .ignore
            .iter()
            .any(|p| !next.ignore.iter().any(|q| q == p))
        {
            return true;
        }
        if self
            .protect_read_only
            .iter()
            .any(|p| !next.protect_read_only.iter().any(|q| q == p))
        {
            return true;
        }
        false
    }

    /// `true` if any text inspection rule (`secrets`, `pii`, or active
    /// `custom_patterns`) is enabled.
    pub fn has_text_rules(&self) -> bool {
        self.secrets != PolicyMode::Off
            || self.pii != PolicyMode::Off
            || (self.custom_mode != PolicyMode::Off && !self.custom_patterns.is_empty())
    }

    /// Evaluate `text` against `secrets`, `pii`, and `custom_patterns` modes.
    ///
    /// - Under `PolicyMode::Reject`, collects matched class names in
    ///   `rejected_classes` (NEVER returning matched text!).
    /// - Under `PolicyMode::Redact`, replaces matched spans with `[redacted: <class>]`.
    pub fn evaluate_text(&self, text: &str) -> PolicyTextOutcome {
        let mut current = text.to_string();
        let mut rejected: Vec<&'static str> = Vec::new();
        let mut redacted_classes: Vec<&'static str> = Vec::new();
        let mut redacted_count = 0usize;

        let push_unique = |dst: &mut Vec<&'static str>, k: &'static str| {
            if !dst.contains(&k) {
                dst.push(k);
            }
        };

        // 1. Developer secrets (8 shapes)
        match self.secrets {
            PolicyMode::Off => {}
            PolicyMode::Reject => {
                let r = redact::secrets(&current);
                for (k, _) in r.counts {
                    push_unique(&mut rejected, k);
                }
            }
            PolicyMode::Redact => {
                let r = redact::secrets(&current);
                if r.total() > 0 {
                    redacted_count += r.total();
                    for (k, _) in &r.counts {
                        push_unique(&mut redacted_classes, k);
                    }
                    current = r.text.into_owned();
                }
            }
        }

        // 2. Precision-first PII (SSN, EIN, credit cards, ABA routing)
        match self.pii {
            PolicyMode::Off => {}
            PolicyMode::Reject => {
                let r = redact::pii(&current);
                for (k, _) in r.counts {
                    push_unique(&mut rejected, k);
                }
            }
            PolicyMode::Redact => {
                let r = redact::pii(&current);
                if r.total() > 0 {
                    redacted_count += r.total();
                    for (k, _) in &r.counts {
                        push_unique(&mut redacted_classes, k);
                    }
                    current = r.text.into_owned();
                }
            }
        }

        // 3. Bounded custom literal/glob patterns
        if !self.custom_patterns.is_empty() {
            let eff_mode = if self.custom_mode == PolicyMode::Off {
                // If caller added custom patterns without explicitly setting
                // custom_mode, inherit the strictest active mode (or Reject).
                self.secrets.max(self.pii)
            } else {
                self.custom_mode
            };
            match eff_mode {
                PolicyMode::Off => {}
                PolicyMode::Reject => {
                    let r = redact::custom_patterns(&current, &self.custom_patterns);
                    for (k, _) in r.counts {
                        push_unique(&mut rejected, k);
                    }
                }
                PolicyMode::Redact => {
                    let r = redact::custom_patterns(&current, &self.custom_patterns);
                    if r.total() > 0 {
                        redacted_count += r.total();
                        for (k, _) in &r.counts {
                            push_unique(&mut redacted_classes, k);
                        }
                        current = r.text.into_owned();
                    }
                }
            }
        }

        PolicyTextOutcome {
            text: current,
            rejected_classes: rejected,
            redacted_classes,
            redacted_count,
        }
    }

    /// Format a non-echoing rejection error naming ONLY the matched class(es).
    pub fn format_reject_error(classes: &[&str]) -> MnemoError {
        MnemoError::Invalid(format!(
            "privacy policy rejected write: matched {}",
            classes.join(", ")
        ))
    }
}

fn normalize_rule_list(
    raw: Vec<String>,
    max_items: usize,
    max_bytes: usize,
    field: &str,
) -> Result<Vec<String>> {
    let mut set = BTreeSet::new();
    for item in raw {
        let t = item.trim();
        if t.is_empty() {
            return Err(MnemoError::Invalid(format!(
                "policy.privacy: empty entry in '{field}'"
            )));
        }
        if t.len() > max_bytes {
            return Err(MnemoError::Invalid(format!(
                "policy.privacy: entry in '{field}' exceeds {max_bytes} bytes"
            )));
        }
        if t.bytes().any(|b| b.is_ascii_control()) {
            return Err(MnemoError::Invalid(format!(
                "policy.privacy: entry in '{field}' contains control characters"
            )));
        }
        set.insert(t.to_string());
    }
    if set.len() > max_items {
        return Err(MnemoError::Invalid(format!(
            "policy.privacy: '{field}' exceeds maximum of {max_items} entries"
        )));
    }
    Ok(set.into_iter().collect())
}

/// Whether a memory key is inside the reserved `policy.*` namespace.
pub fn is_reserved_policy_key(key: &str) -> bool {
    key.trim()
        .to_ascii_lowercase()
        .starts_with(POLICY_KEY_PREFIX)
}

// --- Root-only `.mnemoignore`, gitignore-style globs & symlink containment ---

/// One parsed rule from root `<repo>/.mnemoignore`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoreRule {
    /// Whether this rule is a `!pattern` negation inside `.mnemoignore`.
    pub negated: bool,
    /// Raw gitignore-style glob pattern (with leading `!` stripped).
    pub pattern: String,
}

/// Root-only `.mnemoignore` rules (evaluated independently of `.gitignore`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MnemoIgnore {
    /// Ordered ignore rules loaded from `<repo_root>/.mnemoignore`.
    pub rules: Vec<IgnoreRule>,
}

impl MnemoIgnore {
    /// Returns `true` if no `.mnemoignore` rules were loaded.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Load `<repo_root>/.mnemoignore` if present. Returns empty if absent.
    pub fn load_root(repo_root: &Path) -> Self {
        let path = repo_root.join(".mnemoignore");
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        Self::parse(&raw)
    }

    /// Parse `.mnemoignore` text (ignoring blank lines and `#` comments;
    /// preserving `!negation` within `.mnemoignore`'s own evaluation).
    pub fn parse(raw: &str) -> Self {
        let mut rules = Vec::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix('!') {
                let pat = rest.trim();
                if !pat.is_empty() {
                    rules.push(IgnoreRule {
                        negated: true,
                        pattern: pat.to_string(),
                    });
                }
            } else {
                rules.push(IgnoreRule {
                    negated: false,
                    pattern: trimmed.to_string(),
                });
            }
        }
        Self { rules }
    }

    /// Whether `rel_path` (normalized forward-slash repo-relative path) is
    /// ignored by `.mnemoignore` alone (last matching rule wins for `!negation`).
    pub fn matches_rel(&self, rel_path: &str) -> bool {
        let mut ignored = false;
        for r in &self.rules {
            if glob_match(&r.pattern, rel_path) {
                ignored = !r.negated;
            }
        }
        ignored
    }
}

/// Pure-Rust linear-time gitignore-style glob matcher (`**`, `*`, `?`,
/// anchored `/`, trailing directory `/`, and basename matching when the pattern
/// has no `/`).
pub fn glob_match(raw_pattern: &str, raw_path: &str) -> bool {
    let mut pat = raw_pattern.trim().replace('\\', "/");
    let path = raw_path
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/')
        .to_string();
    if pat.is_empty() || path.is_empty() {
        return false;
    }

    let dir_only = pat.ends_with('/');
    if dir_only {
        pat = pat.trim_end_matches('/').to_string();
    }
    let anchored = pat.starts_with('/');
    if anchored {
        pat = pat.trim_start_matches('/').to_string();
    }
    if pat.is_empty() {
        return false;
    }

    // For a trailing-slash directory pattern like `taxes/`, match the directory
    // itself or any descendant `taxes/...`.
    if dir_only {
        if !anchored && !pat.contains('/') {
            // Any path segment matches `pat`, e.g. `secrets/` matches `a/secrets/foo`.
            return path
                .split('/')
                .any(|seg| redact::linear_wildcard_match(&pat, seg));
        }
        let dir_glob = format!("{pat}/**");
        return path_glob_segments(&pat, &path) || path_glob_segments(&dir_glob, &path);
    }

    // If pattern contains no `/` and is not anchored with leading `/`:
    // match against the basename OR the full path (standard gitignore rule:
    // `.env*` matches `.env`, `.env.local`, and `sub/.env.local`).
    if !anchored && !pat.contains('/') {
        let base = path.rsplit('/').next().unwrap_or(&path);
        return redact::linear_wildcard_match(&pat, base)
            || redact::linear_wildcard_match(&pat, &path);
    }

    path_glob_segments(&pat, &path)
}

/// Segment-aware `**` glob matching (iterative DP over segments — O(S_p * S_t),
/// zero recursion, zero ReDoS).
fn path_glob_segments(pattern: &str, path: &str) -> bool {
    let p_segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let t_segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let n = t_segs.len();
    // dp[j] = whether p_segs[..i] matches t_segs[..j]
    let mut dp = vec![false; n + 1];
    dp[0] = true;
    for &seg in &p_segs {
        let mut next = vec![false; n + 1];
        if seg == "**" {
            // `**` matches 0 or more path segments.
            let mut seen = false;
            for j in 0..=n {
                if dp[j] {
                    seen = true;
                }
                next[j] = seen;
            }
        } else {
            for j in 0..n {
                if dp[j] && redact::linear_wildcard_match(seg, t_segs[j]) {
                    next[j + 1] = true;
                }
            }
        }
        dp = next;
    }
    dp[n]
}

/// Canonicalize `path` if it exists; otherwise canonicalize its nearest
/// existing ancestor and rejoin the remaining tail components (`REV-036.2`
/// symlink + `..` containment even for not-yet-created files inside symlinked dirs).
pub fn canonicalize_nearest_ancestor(path: &Path) -> PathBuf {
    let lex = lexical_normalize(path);
    if let Ok(c) = std::fs::canonicalize(&lex) {
        return c;
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = lex.as_path();
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Ok(c) = std::fs::canonicalize(parent) {
            let mut out = c;
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        cur = parent;
    }
    lex
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve BOTH the raw repo-relative candidate path AND the symlink-resolved
/// target path (relative to canonical `repo_root`, or absolute fallback if it
/// escapes `repo_root`), plus `escaped_root` flag when `..` or a symlink exits
/// `repo_root` (`REV-036.2`).
#[derive(Clone, Debug)]
pub struct ResolvedPathCandidates {
    /// All normalized candidate paths to test against glob rules (raw repo-rel +
    /// symlink-resolved repo-rel when distinct).
    pub candidates: Vec<String>,
    /// `true` if `raw_path` escaped outside `repo_root` via `..` or symlink.
    pub escaped_root: bool,
    /// `true` if the raw path itself resides inside `repo_root` (`!raw_escaped`),
    /// but symlink resolution escaped outside `repo_root` (`sym_escaped`).
    /// Blocks absolute in-repo symlinks (e.g. `/abs/repo/link` -> `/etc/passwd`)
    /// passed by editor `PreToolUse` hooks (`RB-028.2`).
    pub in_root_escaped: bool,
}

/// Workspace-local brain directory for non-git workspaces (and migrated repos).
pub const WORKSPACE_BRAIN_DIR: &str = ".mnemo";
/// macOS iCloud-excluded workspace-local brain directory (`*.nosync` parity).
pub const WORKSPACE_BRAIN_DIR_NOSYNC: &str = ".mnemo.nosync";
/// Project brain filename inside `<git-common-dir>/mnemo/`, `<workspace>/.mnemo/`,
/// or `<workspace>/.mnemo.nosync/`.
pub const WORKSPACE_BRAIN_FILE: &str = "project.mnemo";

/// Drop Windows' `\\?\` verbatim prefix for paths under 260 characters so
/// canonicalized paths compare cleanly and print naturally.
fn plain_path(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.len() < 260 && rest.as_bytes().get(1) == Some(&b':') => {
            PathBuf::from(rest)
        }
        _ => p,
    }
}

fn canonical_path(p: &Path) -> PathBuf {
    std::fs::canonicalize(p)
        .map(plain_path)
        .unwrap_or_else(|_| lexical_normalize(p))
}

fn canonical_home() -> Option<PathBuf> {
    let raw = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())?;
    Some(canonical_path(&PathBuf::from(raw)))
}

/// Returns `true` if `dir` canonicalizes to the user's home directory (`$HOME` /
/// `%USERPROFILE%`) or a filesystem root (`/` or `C:\`).
///
/// Project brain auto-discovery and creation refuse both locations so a stray
/// `~/.mnemo/project.mnemo` or `/.mnemo/project.mnemo` can never collide with
/// `~/.mnemo/personal.mnemo` or hijack unrelated folders (`REV-048.1`).
pub fn is_home_or_root(dir: &Path) -> bool {
    let canon = canonical_path(dir);
    if canon.parent().is_none() {
        return true;
    }
    canonical_home().as_deref() == Some(canon.as_path())
}

/// RB-011.2 / REV-048.1: a project brain discovered without an explicit path
/// must be a real file in a real directory. A symbolic link in either place is
/// refused so an untrusted directory cannot redirect discovery to another brain.
pub fn check_brain_no_symlink(brain: &Path) -> std::result::Result<(), String> {
    let dir = brain.parent().unwrap_or(brain);
    for p in [dir, brain] {
        if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!(
                "{} is a symbolic link; a project brain found without a path must be a real \
                 file in a real directory (give the brain's path to use it)",
                p.display()
            ));
        }
    }
    Ok(())
}

fn check_single_dot_brain_dir(
    dir: &Path,
    subdir_name: &str,
) -> std::result::Result<Option<PathBuf>, String> {
    let dot = dir.join(subdir_name);
    match std::fs::symlink_metadata(&dot) {
        Ok(m) if m.file_type().is_symlink() => Err(format!(
            "{} is a symbolic link; a project brain found without a path must be a real \
             file in a real directory (give the brain's path to use it)",
            dot.display()
        )),
        Ok(m) if m.is_dir() => {
            let brain = dot.join(WORKSPACE_BRAIN_FILE);
            match std::fs::symlink_metadata(&brain) {
                Ok(bm) if bm.file_type().is_symlink() => Err(format!(
                    "{} is a symbolic link; a project brain found without a path must be a real \
                     file in a real directory (give the brain's path to use it)",
                    brain.display()
                )),
                Ok(bm) if bm.is_file() => Ok(Some(brain)),
                _ => Ok(None),
            }
        }
        _ => Ok(None),
    }
}

/// Inspect `dir` for an in-workspace non-git brain at `<dir>/.mnemo/project.mnemo`
/// or `<dir>/.mnemo.nosync/project.mnemo`.
///
/// Refuses symlinks on `.mnemo`, `.mnemo.nosync`, and `project.mnemo`, and fails
/// loudly naming both paths if BOTH exist in the same workspace directory.
pub fn find_in_workspace_dot_brain(dir: &Path) -> std::result::Result<Option<PathBuf>, String> {
    let std_brain = check_single_dot_brain_dir(dir, WORKSPACE_BRAIN_DIR)?;
    let nosync_brain = check_single_dot_brain_dir(dir, WORKSPACE_BRAIN_DIR_NOSYNC)?;
    match (std_brain, nosync_brain) {
        (Some(a), Some(b)) => Err(format!(
            "split-brain conflict for workspace {}: found BOTH {} and {}; refusing to pick one \
             silently (move or remove one of the duplicate brains)",
            dir.display(),
            a.display(),
            b.display()
        )),
        (Some(a), None) => Ok(Some(a)),
        (None, Some(b)) => Ok(Some(b)),
        (None, None) => Ok(None),
    }
}

/// Priority 1b (`REV-048.1`): inside a Git repository whose
/// `<git-common-dir>/mnemo/project.mnemo` does not exist yet, check
/// `<git-toplevel>/.mnemo/project.mnemo` and
/// `<git-toplevel>/.mnemo.nosync/project.mnemo` so a non-git workspace that
/// later runs `git init` seamlessly adopts its existing brain instead of
/// creating a second empty one.
///
/// Refuses symlinks on `.mnemo`, `.mnemo.nosync`, and `project.mnemo`, fails
/// loudly if both exist, and skips `$HOME` / `/`.
pub fn find_migrated_git_workspace_brain(
    toplevel: &Path,
) -> std::result::Result<Option<PathBuf>, String> {
    if is_home_or_root(toplevel) {
        return Ok(None);
    }
    find_in_workspace_dot_brain(toplevel)
}

/// Resolve an existing project brain for a Git workspace `(toplevel, git_common_dir)`:
/// checks `<git-common-dir>/mnemo/project.mnemo`, migrated
/// `<toplevel>/.mnemo[.nosync]/project.mnemo`, AND `~/.mnemo/workspaces.json`
/// (checking both `toplevel` and, for linked Git worktrees, the main checkout
/// derived from `git_common_dir`).
///
/// Enforces RB-011.2 symlink refusal and fails loudly on split-brain conflicts
/// when BOTH an in-workspace brain and a distinct `workspaces.json` binding
/// (or distinct worktree vs. main-checkout bindings) exist.
pub fn resolve_git_workspace_brain(
    toplevel: &Path,
    git_common_dir: &Path,
) -> std::result::Result<Option<PathBuf>, String> {
    let git_brain = git_common_dir.join("mnemo").join(WORKSPACE_BRAIN_FILE);
    check_brain_no_symlink(&git_brain)?;
    let migrated = find_migrated_git_workspace_brain(toplevel)?;
    let in_workspace = if git_brain.is_file() {
        Some(git_brain)
    } else {
        migrated
    };
    let bound =
        crate::workspaces::lookup_git_workspace_binding(toplevel, git_common_dir)?.map(|(_, b)| b);
    crate::workspaces::check_dual_brain_conflict(
        toplevel,
        in_workspace.as_deref(),
        bound.as_deref(),
    )?;
    Ok(bound.or(in_workspace))
}

/// Priority 2 (`REV-048.1`, `REV-050.1`): walk up ancestor directories from
/// `start` looking for either an existing `<dir>/.mnemo/project.mnemo`,
/// `<dir>/.mnemo.nosync/project.mnemo`, or a machine-local binding in
/// `~/.mnemo/workspaces.json`.
///
/// - Stops strictly BEFORE canonicalized `$HOME` and filesystem root `/` so a
///   stray `~/.mnemo/project.mnemo` or tampered `$HOME`/`/` registry key can
///   never hijack unrelated folders.
/// - Refuses symlinks on `~/.mnemo`, `~/.mnemo/workspaces.json`, `.mnemo`,
///   `.mnemo.nosync`, and target brain paths (`RB-011.2`).
/// - Fails loudly if BOTH an in-workspace brain and a `workspaces.json` binding
///   (or both `.mnemo` and `.mnemo.nosync`) exist for the same workspace root.
///
/// Returns `Ok(Some((workspace_root, brain_path)))` when found.
pub fn find_non_git_workspace_brain(
    start: &Path,
) -> std::result::Result<Option<(PathBuf, PathBuf)>, String> {
    let reg = crate::workspaces::load_read_only()?;
    let start_canon = canonical_path(start);
    let home_canon = canonical_home();
    let mut cur = Some(start_canon.as_path());
    while let Some(dir) = cur {
        if dir.parent().is_none() {
            break;
        }
        if home_canon.as_deref() == Some(dir) {
            break;
        }
        let dot_brain = find_in_workspace_dot_brain(dir)?;
        let bound_brain = reg.lookup_for_root(dir);
        if let Some(ref bound) = bound_brain {
            check_brain_no_symlink(bound)?;
            crate::workspaces::check_dual_brain_conflict(dir, dot_brain.as_deref(), Some(bound))?;
            return Ok(Some((dir.to_path_buf(), bound.clone())));
        }
        if let Some(brain) = dot_brain {
            return Ok(Some((dir.to_path_buf(), brain)));
        }
        cur = dir.parent();
    }
    Ok(None)
}

/// Discover the workspace root from `start` (`REV-048.1`):
/// 1. Nearest ancestor containing `.git`,
/// 2. Else nearest ancestor containing `.mnemo/project.mnemo` (stopping
///    strictly before `$HOME` and `/`, refusing symlinks),
/// 3. Else `start`.
pub fn detect_workspace_root_from_dir(start: &Path) -> PathBuf {
    let mut cur = start;
    loop {
        if cur.join(".git").exists() {
            return canonical_path(cur);
        }
        match cur.parent() {
            Some(p) => cur = p,
            None => break,
        }
    }
    if let Ok(Some((root, _))) = find_non_git_workspace_brain(start) {
        return root;
    }
    start.to_path_buf()
}

/// Discover the workspace root from `std::env::current_dir()` (`RB-028.1`,
/// `REV-048.1`): nearest ancestor containing `.git`, else nearest ancestor
/// containing `.mnemo/project.mnemo` (stopping strictly before `$HOME` and `/`),
/// else `current_dir()`. Used by Python/Node bindings and MCP so root
/// `.mnemoignore`, `link --role canonical`, `render`, and `protect.read_only`
/// apply uniformly in both git and non-git workspaces.
pub fn detect_workspace_root_from_cwd() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    Some(detect_workspace_root_from_dir(&cwd))
}

/// Resolve BOTH raw repo-relative and symlink-resolved candidate paths
/// (via nearest existing ancestor) for `raw_path` relative to `repo_root`.
pub fn resolve_candidate_paths(repo_root: Option<&Path>, raw_path: &str) -> ResolvedPathCandidates {
    let trimmed = raw_path
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .strip_prefix("file:")
        .unwrap_or(raw_path.trim().trim_matches('"').trim_matches('\''));
    if trimmed.is_empty() {
        return ResolvedPathCandidates {
            candidates: Vec::new(),
            escaped_root: false,
            in_root_escaped: false,
        };
    }

    let mut candidates: Vec<String> = Vec::new();
    let mut push_cand = |s: String| {
        let norm = s
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches('/')
            .trim_end_matches('/')
            .to_string();
        if !norm.is_empty() && !candidates.iter().any(|x| x == &norm) {
            candidates.push(norm);
        }
    };

    let p = Path::new(trimmed);
    let Some(root) = repo_root else {
        let lex = lexical_normalize(p);
        let escaped = lex.components().any(|c| matches!(c, Component::ParentDir));
        push_cand(lex.to_string_lossy().into_owned());
        return ResolvedPathCandidates {
            candidates,
            escaped_root: escaped,
            in_root_escaped: false,
        };
    };

    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| lexical_normalize(root));
    // 1. Raw repo-relative path (before following symlinks)
    let joined_raw = if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    };
    let lex_joined = lexical_normalize(&joined_raw);
    let lex_root = lexical_normalize(root);
    let mut raw_rel = lex_joined
        .strip_prefix(&lex_root)
        .or_else(|_| lex_joined.strip_prefix(&canon_root))
        .ok()
        .map(|r| r.to_string_lossy().into_owned());
    // Cross-platform alias prefix check (Windows 8.3 short paths like `RUNNER~1`
    // vs `runneradmin`, `\\?\` verbatim prefixes, or macOS `/var` -> `/private/var`):
    // walk shortest-to-longest prefixes of `lex_joined` without descending into
    // in-repo symlinks; the first prefix whose canonical path equals `canon_root`
    // yields the exact raw repo-relative tail.
    if raw_rel.is_none() && p.is_absolute() {
        let comps: Vec<_> = lex_joined.components().collect();
        let mut pref = PathBuf::new();
        for (idx, comp) in comps.iter().enumerate() {
            pref.push(comp.as_os_str());
            if let Ok(c) = std::fs::canonicalize(&pref) {
                if c == canon_root {
                    let mut tail = PathBuf::new();
                    for rem in &comps[idx + 1..] {
                        tail.push(rem.as_os_str());
                    }
                    raw_rel = Some(tail.to_string_lossy().into_owned());
                    break;
                }
            }
        }
    }
    let raw_escaped = raw_rel.is_none();
    if let Some(rr) = raw_rel {
        push_cand(rr);
    } else if !p.is_absolute() {
        // Still record cleaned path so patterns like `.env*` match basename even on escape.
        push_cand(trimmed.to_string());
    } else {
        push_cand(lex_joined.to_string_lossy().into_owned());
    }

    // 2. Symlink-resolved target path via nearest existing ancestor
    let resolved = canonicalize_nearest_ancestor(&joined_raw);
    let sym_rel = resolved
        .strip_prefix(&canon_root)
        .ok()
        .map(|r| r.to_string_lossy().into_owned());
    let sym_escaped = sym_rel.is_none();
    if let Some(sr) = sym_rel {
        push_cand(sr);
    } else {
        push_cand(resolved.to_string_lossy().into_owned());
    }

    ResolvedPathCandidates {
        candidates,
        escaped_root: raw_escaped || sym_escaped,
        in_root_escaped: !raw_escaped && sym_escaped,
    }
}

/// Evaluate `union(brain_policy.ignore, workspace_.mnemoignore)` against BOTH
/// raw repo-relative and symlink-resolved candidate paths (`REV-036.2`).
///
/// `!negation` inside `.mnemoignore` can NEVER weaken a rule in
/// `brain_policy.ignore`.
pub fn path_is_ignored(
    brain_policy: &PrivacyPolicy,
    workspace_ignore: &MnemoIgnore,
    repo_root: Option<&Path>,
    raw_path: &str,
) -> Option<String> {
    if brain_policy.ignore.is_empty() && workspace_ignore.rules.is_empty() {
        return None;
    }
    let resolved = resolve_candidate_paths(repo_root, raw_path);
    let trimmed = raw_path
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .strip_prefix("file:")
        .unwrap_or(raw_path.trim().trim_matches('"').trim_matches('\''));
    if (!Path::new(trimmed).is_absolute() && resolved.escaped_root) || resolved.in_root_escaped {
        return Some("outside-root".to_string());
    }
    for cand in &resolved.candidates {
        for pat in &brain_policy.ignore {
            if glob_match(pat, cand) {
                return Some(pat.clone());
            }
        }
        if workspace_ignore.matches_rel(cand) {
            return Some(".mnemoignore".to_string());
        }
    }
    None
}

/// Evaluate `protect_read_only` globs against BOTH raw repo-relative and
/// symlink-resolved candidate paths (`REV-036.2`). Returns the first matching
/// glob rule when protected.
pub fn path_is_protected(
    protect_globs: &[String],
    repo_root: Option<&Path>,
    raw_path: &str,
) -> Option<String> {
    if protect_globs.is_empty() {
        return None;
    }
    let resolved = resolve_candidate_paths(repo_root, raw_path);
    let trimmed = raw_path
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .strip_prefix("file:")
        .unwrap_or(raw_path.trim().trim_matches('"').trim_matches('\''));
    if (!Path::new(trimmed).is_absolute() && resolved.escaped_root) || resolved.in_root_escaped {
        return Some("outside-root".to_string());
    }
    for cand in &resolved.candidates {
        for pat in protect_globs {
            if glob_match(pat, cand) {
                return Some(pat.clone());
            }
        }
    }
    None
}
