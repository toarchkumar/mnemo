"""Deterministic Track A SWE Memory & Decision Provenance corpus generator.

Zero external API keys, zero network calls, fully seeded and reproducible.

Generates:
- >= 340 live engineering memories across 12 software subsystems (plus superseded
  historical revisions so append-only baselines accumulate realistic stale notes).
- 24 multi-revision keyed decision chains (2-4 versions each) testing BOTH
  Latest-Truth@1 and Stale-Leak Rate (% of top-5 results that return outdated
  superseded versions as current).
- File-anchored confirmed [Fact] records (`--ref src/...`) and unconfirmed
  [Hypothesis] records.
- 300 archived session turns (240 marker-only tool/heartbeat boilerplate turns
  + 60 substantive turns) to measure `mnemo compact` marker-turn folding savings.
- 100 labeled evaluation queries across 4 slices:
    1. semantic_paraphrase (25): zero exact lexical overlap with target terms
    2. exact_identifier    (25): exact symbols, codes, finding IDs, wire tags
    3. decision_supersession (24): latest-truth + stale-leak measurement
    4. abstention          (26): 13 unanchored negative targets ([Unknown] rate)
                                 paired with 13 real anchored confirmed targets
                                 (False-Abstention rate)
"""

from __future__ import annotations

from dataclasses import dataclass, field
import random
from typing import Dict, List, Optional, Tuple

DEFAULT_SEED = 20261210


@dataclass(frozen=True)
class MemoryRecord:
    """One chronological write into the memory store."""

    doc_id: str
    content: str
    memory_type: str  # "semantic" | "procedural" | "episodic"
    key: Optional[str] = None
    refs: Tuple[str, ...] = ()
    epistemic: Optional[str] = None  # "fact" | "hypothesis" | None (unconfirmed)
    confirmed: bool = False
    is_superseded: bool = False
    superseded_by: Optional[str] = None
    subsystem: str = "core"
    day_offset: int = 0  # days since corpus epoch (monotonically non-decreasing)


@dataclass(frozen=True)
class EvalQuery:
    """One labeled evaluation query in Track A."""

    query_id: str
    slice_name: str  # semantic_paraphrase | exact_identifier | decision_supersession | abstention
    query: str
    relevant_ids: Tuple[str, ...] = ()  # expected current live doc_ids
    stale_ids: Tuple[str, ...] = ()  # superseded doc_ids that MUST NOT leak
    is_abstention_target: bool = False  # True => unanchored target expecting [Unknown]
    is_anchored_target: bool = False  # True => real anchored confirmed file expecting non-[Unknown]
    target_ref: Optional[str] = None  # repo file path for `why`/abstention queries


@dataclass(frozen=True)
class TurnRecord:
    """One archived session turn (for marker-turn compact folding benchmark)."""

    thread_id: str
    turn_id: str
    role: str
    content: str
    is_marker: bool


@dataclass
class TrackACorpus:
    """Complete deterministic Track A benchmark dataset."""

    seed: int
    mode: str  # "full" | "smoke"
    records: List[MemoryRecord]
    queries: List[EvalQuery]
    turns: List[TurnRecord]
    repo_files: List[str] = field(default_factory=list)

    @property
    def live_records(self) -> List[MemoryRecord]:
        return [r for r in self.records if not r.is_superseded]

    @property
    def superseded_records(self) -> List[MemoryRecord]:
        return [r for r in self.records if r.is_superseded]


# ---------------------------------------------------------------------------
# 1. 24 Multi-Revision Keyed Decision Chains (2-4 revisions each)
#    Each entry: (key, subsystem, ref_file, query, [v1, v2, ..., v_latest])
# ---------------------------------------------------------------------------

_DECISION_CHAINS: List[Tuple[str, str, str, str, List[str]]] = [
    (
        "decision.auth-jwt-alg",
        "auth",
        "src/auth/jwt_verifier.rs",
        "What signing algorithm do we currently use for service JWTs?",
        [
            "Service authentication uses HS256 shared-secret HMAC JWTs distributed via environment variables.",
            "Service authentication migrated to RS256 2048-bit RSA JWTs with centralized JWKS polling every 60s.",
            "Service authentication now uses EdDSA Ed25519 JWTs with 30-day JWKS key rotation for offline verification.",
        ],
    ),
    (
        "decision.kdf-profile",
        "crypto",
        "src/crypto/kdf.rs",
        "What key derivation function and memory cost protect passphrase-encrypted files?",
        [
            "Passphrase encryption derives master keys using PBKDF2-HMAC-SHA256 with 100,000 iterations.",
            "Passphrase encryption upgraded to Argon2i with 16 MiB memory cost and 2 iterations.",
            "Passphrase encryption standardized on Argon2id with 64 MiB memory cost, 3 iterations, and 4 lanes.",
        ],
    ),
    (
        "decision.vector-precision",
        "storage",
        "src/storage/vectors.rs",
        "How are embedding vectors quantized on disk inside the single storage file?",
        [
            "Embedding vectors are persisted on disk as uncompressed IEEE-754 float32 arrays (1,536 bytes per 384-dim vector).",
            "Embedding vectors are stored as IEEE-754 half-precision fp16 columns (768 bytes per 384-dim vector), cutting storage in half with negligible recall loss.",
        ],
    ),
    (
        "decision.wal-checksum",
        "storage",
        "src/storage/wal_replay.rs",
        "Which checksum algorithm validates write-ahead log frames during crash recovery?",
        [
            "Write-ahead log frames were stored as newline-delimited JSON without per-frame integrity checksums.",
            "Write-ahead log frames moved to binary framing verified with CRC32-IEEE software checksums.",
            "Write-ahead log frames now use hardware-accelerated CRC32C Castagnoli checksums with explicit magic tail markers.",
        ],
    ),
    (
        "decision.session-wait-mechanism",
        "cli",
        "src/cli/wait.rs",
        "How does the background waiter detect newly posted messages without burning CPU?",
        [
            "The background waiter polls the database file every 5 seconds in a fixed sleep loop.",
            "The background waiter uses adaptive exponential backoff polling between 500ms and 10 seconds.",
            "The background waiter watches the file using OS kernel notifications (kqueue on macOS, inotify on Linux) with a zero-lock sidecar stat check.",
        ],
    ),
    (
        "decision.ann-index-layout",
        "index",
        "src/index/ivfpq.rs",
        "Which IVF+PQ on-disk layout is used to accelerate first search after opening?",
        [
            "The IVF+PQ index stores partition postings as individual MessagePack structs (layout 1), requiring full deserialization on first query.",
            "The IVF+PQ index now uses flat little-endian partition-major binary arrays (V9_INDEX_LAYOUT = 2) for 10x faster cold index load.",
        ],
    ),
    (
        "decision.rate-limit-store",
        "api",
        "src/api/rate_limit.rs",
        "Where is per-tenant API rate limit state currently enforced?",
        [
            "Per-tenant API rate limits use an in-process fixed-window HashMap counter reset every 60 seconds.",
            "Per-tenant API rate limits moved to a sliding-window counter backed by Redis INCR with TTL.",
            "Per-tenant API rate limits now run a token-bucket Lua script in Redis Cluster with burst cap 200 req/s and graceful local fallback.",
        ],
    ),
    (
        "decision.mcp-transport",
        "mcp",
        "src/mcp/server.rs",
        "Which transport and locking strategy does the local MCP server use by default?",
        [
            "The local MCP server listens on an exclusive TCP localhost socket and holds an exclusive file lock for its entire lifetime.",
            "The local MCP server runs over stdio JSON-RPC 2.0 in exclusive lock mode, blocking concurrent CLI writes.",
            "The local MCP server defaults to stdio JSON-RPC 2.0 in shared-lock mode, acquiring the file lock only per tool call so parallel agents never block.",
        ],
    ),
    (
        "decision.transcript-compression",
        "storage",
        "src/storage/turns.rs",
        "How are archived conversation turns compressed to control file growth?",
        [
            "Archived conversation turns are written uncompressed as plain UTF-8 pages.",
            "Archived conversation turns are individually gzip-compressed at level 6 upon ingestion.",
            "Archived conversation turns older than the hot window are batch-compressed with zstd level 3 and marker-only boilerplate turns drop their vectors on compact.",
        ],
    ),
    (
        "decision.sync-envelope-format",
        "sync",
        "src/sync/envelope.rs",
        "What wire format and conflict model does folder-based encrypted sync use?",
        [
            "Folder sync copies the entire encrypted database file via last-writer-wins rsync overwrites.",
            "Folder sync exports plaintext JSON patch files reconciled by wall-clock timestamps.",
            "Folder sync exchanges AES-256-GCM encrypted change-set envelopes (MNSYNC1) reconciled by HLC causal timestamps and pure deterministic CRDT merge laws.",
        ],
    ),
    (
        "decision.pretool-guardrail-mode",
        "hooks",
        "src/hooks/guardrail.rs",
        "How does the PreToolUse hook surface confirmed architectural constraints before file edits?",
        [
            "PreToolUse hooks emit blocking deny decisions for every file matching a stored memory.",
            "PreToolUse hooks emit permissionDecision allow alongside injected context notes.",
            "PreToolUse hooks stay strictly advisory with additionalContext under 600 bytes, never emit permissionDecision allow, and short-circuit unanchored files in under 5ms via sidecar Bloom check.",
        ],
    ),
    (
        "decision.secret-redaction-scope",
        "security",
        "src/security/redact.rs",
        "What sensitive patterns are scrubbed automatically before generating shareable decision briefs?",
        [
            "Decision briefs print raw stored memory strings verbatim without redaction.",
            "Decision briefs strip only AWS access keys using a single regex.",
            "Decision briefs exclude private visibility and unverified SECURITY records, and redact GitHub/AWS/API tokens, bearer credentials, PEM blocks, and literal /Users or /home username paths.",
        ],
    ),
    (
        "decision.embedder-model",
        "ml",
        "src/ml/embedder.rs",
        "Which local embedding model is pinned as the default zero-API-key built-in embedder?",
        [
            "Default local embeddings require a running external Ollama daemon with nomic-embed-text.",
            "Default local embeddings use sentence-transformers all-MiniLM-L6-v2 via Python subprocess.",
            "Default local embeddings run Snowflake/snowflake-arctic-embed-xs (384-dim, CLS pooling, arctic query prefix) in-process via Candle with pinned safetensors SHA-256.",
        ],
    ),
    (
        "decision.inspector-write-safety",
        "ui",
        "src/ui/inspect.rs",
        "What CSRF and write protections guard the local browser inspector confirm endpoint?",
        [
            "The local browser inspector runs strictly read-only with no mutation endpoints.",
            "The local browser inspector accepts POST /api/confirm using only a query-string token.",
            "The local browser inspector enforces a 5-layer CSRF defense (Host loopback check, Origin/Referer match, Sec-Fetch-Site same-origin, application/json content-type, and X-Mnemo-Token header) with --read-only opt-out.",
        ],
    ),
    (
        "decision.bm25-tokenizer",
        "search",
        "src/search/tokenizer.rs",
        "How does the BM25 keyword tokenizer handle dotted, hyphenated, and snake_case code identifiers?",
        [
            "BM25 tokenization splits strictly on non-alphanumeric punctuation, destroying symbols like RB-024.2 and snake_case names.",
            "BM25 tokenizer v2 indexes both the intact compound identifier token (RB-024.2, compute_preview_hash, hook.guardrail-refs) and its split sub-tokens for exact symbol recall.",
        ],
    ),
    (
        "decision.backup-retention",
        "ops",
        "src/ops/backup.rs",
        "What is the automated backup rotation policy for production encrypted brains?",
        [
            "Backups overwrite a single daily snapshot file with zero history retention.",
            "Backups retain 3 uncompressed snapshots without verifying page decryption.",
            "Backups write dated encrypted copies verified with full page decrypt checks and retain the newest 14 snapshots (--keep 14).",
        ],
    ),
    (
        "decision.ci-formal-verification",
        "ci",
        "src/ci/kani.rs",
        "How is the pure CRDT sync merge state machine formally verified in CI?",
        [
            "Sync merge convergence is tested solely via 10 hand-written unit test fixtures.",
            "Sync merge convergence uses randomized proptest fuzzing for 256 cases per PR.",
            "Sync merge convergence is formally bounded-model-checked by 53 Kani/CBMC proofs sharded across 4 CI jobs plus proptest state machines.",
        ],
    ),
    (
        "decision.keychain-storage",
        "security",
        "src/security/keychain.rs",
        "How are project brain encryption keys stored on macOS developer workstations?",
        [
            "Project brain passphrases are stored in a gitignored .env plaintext file inside the repository.",
            "Project brain encryption keys are random 256-bit keys stored in the OS Keychain indexed by brain UUID with a human-readable offline recovery code.",
        ],
    ),
    (
        "decision.personal-brain-symlink",
        "cli",
        "src/cli/personal.rs",
        "How does personal brain discovery treat symlinks for default vs explicit env-var paths?",
        [
            "Personal brain open follows all symlinks unconditionally on every platform.",
            "Personal brain open refuses any symlink ancestor even when MNEMO_PERSONAL_BRAIN points inside macOS /tmp.",
            "Auto-discovered ~/.mnemo/personal.mnemo refuses symlinks on both file and ancestor directories, while explicit MNEMO_PERSONAL_BRAIN refuses a symlink leaf but permits symlinked ancestor directories such as macOS /tmp -> /private/tmp.",
        ],
    ),
    (
        "decision.federated-framing",
        "mcp",
        "src/mcp/federated.rs",
        "How are results from attached read-only brains framed and prioritized against the primary brain?",
        [
            "Attached brain results are merged flat into primary results with no provenance label.",
            "Attached brain results carry [brain=<alias> (ro)] tags without trust-boundary framing.",
            "Attached brain results are wrapped in FEDERATED_FRAMING, tagged with brain_provenance_tag (external marker on non-personal brains), sorted strictly after primary hits, and never overwrite primary [Unknown] status.",
        ],
    ),
    (
        "decision.confirm-idempotency",
        "provenance",
        "src/provenance/confirm.rs",
        "What happens when a caller confirms an already-confirmed memory a second time?",
        [
            "Re-confirming an already-confirmed memory rewrites confirmed_at to the current timestamp and advances the HLC clock.",
            "Re-confirming an already-confirmed memory with unchanged refs is a strict no-op (zero put, zero HLC advance) and attaching new refs preserves the original confirmed_at, confirmed_by, and confirmed_via.",
        ],
    ),
    (
        "decision.telemetry-policy",
        "ops",
        "src/ops/telemetry.rs",
        "Does the CLI collect anonymous usage telemetry or crash reports?",
        [
            "The CLI sends opt-out anonymous command counts to a PostHog endpoint on exit.",
            "The CLI is strictly zero-telemetry: zero analytics beacons, zero phone-home endpoints, and zero network calls except explicit model download or user-triggered release installs.",
        ],
    ),
    (
        "decision.cache-eviction",
        "cache",
        "src/cache/eviction.rs",
        "What eviction policy governs the embedded LLM result cache inside the single file?",
        [
            "The embedded result cache grows unbounded until manual purge.",
            "The embedded result cache evicts entries strictly by FIFO insertion timestamp.",
            "The embedded result cache uses an LRU byte-budgeted eviction policy with per-entry TTL and optional semantic cosine lookup.",
        ],
    ),
    (
        "decision.snapshot-pruning",
        "storage",
        "src/storage/snapshots.rs",
        "How many point-in-time snapshots are retained by default across committed flushes?",
        [
            "Every flush creates an immutable snapshot kept forever, causing linear metadata growth.",
            "Point-in-time snapshots retain a bounded ring window (default 32 snapshots, configurable via set_max_snapshots) reclaimed during compaction.",
        ],
    ),
]


# ---------------------------------------------------------------------------
# 2. 25 Semantic Paraphrase Targets (ZERO distinctive keyword overlap with query)
#    Each entry: (doc_id, subsystem, ref_file, query, memory_text)
# ---------------------------------------------------------------------------

_SEMANTIC_PARAPHRASES: List[Tuple[str, str, str, str, str]] = [
    (
        "sem-01",
        "storage",
        "src/storage/durability.rs",
        "How do we keep sudden power loss from leaving half-written garbage on disk?",
        "Durability relies on copy-on-write page allocation followed by an atomic directory rename and fsync barrier.",
    ),
    (
        "sem-02",
        "auth",
        "src/auth/revocation.rs",
        "What stops a stolen employee credential from working immediately after termination?",
        "Short-lived 15-minute access tokens pair with an in-memory Bloom revocation filter refreshed on IAM webhook events.",
    ),
    (
        "sem-03",
        "api",
        "src/api/backpressure.rs",
        "How does the gateway avoid falling over when a single noisy tenant sends a sudden traffic spike?",
        "Admission control enforces per-caller concurrency semaphores and sheds excess load early with HTTP 429 Retry-After headers.",
    ),
    (
        "sem-04",
        "sync",
        "src/sync/clock.rs",
        "What prevents laptops with slightly drifted wall clocks from losing newer edits during offline merges?",
        "Hybrid logical clocks combine monotonic counters with bounded physical timestamps so causal ordering survives clock skew.",
    ),
    (
        "sem-05",
        "crypto",
        "src/crypto/zeroize.rs",
        "How do we prevent sensitive secret bytes from lingering in freed RAM or crash dumps?",
        "Key material buffers wrap the zeroize crate so Drop scrubs memory with volatile writes before deallocation.",
    ),
    (
        "sem-06",
        "search",
        "src/search/scoring.rs",
        "Why do old forgotten notes sink below frequently referenced active project conventions?",
        "Ranking blends cosine relevance with exponential age decay and logarithmic access-frequency reinforcement.",
    ),
    (
        "sem-07",
        "cli",
        "src/cli/locking.rs",
        "How do multiple terminal tabs read the shared repository database simultaneously without colliding?",
        "Advisory flock reader-writer coordination lets concurrent readers proceed in parallel while serializing brief writers.",
    ),
    (
        "sem-08",
        "ml",
        "src/ml/download.rs",
        "How do we guarantee a tampered model weights file from a compromised mirror is never executed?",
        "Every downloaded safetensors artifact is verified against a compile-time pinned SHA-256 digest before mmap loading.",
    ),
    (
        "sem-09",
        "ci",
        "src/ci/repro.rs",
        "What stops third-party Rust dependencies from silently pulling in copyleft licenses or vulnerable crates?",
        "Continuous integration runs cargo-deny against deny.toml to reject GPL dependencies and RustSec advisories.",
    ),
    (
        "sem-10",
        "ops",
        "src/ops/cloudsync.rs",
        "Why do we warn engineers never to keep the active encrypted database inside iCloud Drive or Dropbox?",
        "Background desktop sync daemons race with POSIX file locks and can interleave stale pages from two machines.",
    ),
    (
        "sem-11",
        "hooks",
        "src/hooks/loop_guard.rs",
        "What prevents an automated coding assistant from getting trapped in an infinite self-prompting cycle?",
        "Continuation hooks enforce a per-session stop cap, hop-count ceiling, and cooldown window stored in sidecar notes.",
    ),
    (
        "sem-12",
        "ui",
        "src/ui/binding.rs",
        "Why can a remote attacker on the same Wi-Fi network never reach the local browser dashboard?",
        "The embedded HTTP listener binds exclusively to 127.0.0.1 ephemeral loopback ports and rejects non-loopback Host headers.",
    ),
    (
        "sem-13",
        "storage",
        "src/storage/tombstone.rs",
        "Why do deleted entries not reappear when an offline laptop reconnects and merges its old copy?",
        "Removal appends a durable tombstone marker keyed by ULID so replication propagates erasures across replicas.",
    ),
    (
        "sem-14",
        "mcp",
        "src/mcp/injection.rs",
        "How do we keep untrusted text saved in a note from hijacking the assistant's system instructions?",
        "Tool responses wrap retrieved payloads in explicit data-not-instructions framing and escape XML boundary tags.",
    ),
    (
        "sem-15",
        "security",
        "src/security/disclosure.rs",
        "How do we track unpatched vulnerability reports in the shared workspace without leaking them into git?",
        "Unfixed security records stay marked private visibility and are omitted from git exports until verified against a release tag.",
    ),
    (
        "sem-16",
        "cache",
        "src/cache/dedup.rs",
        "How do we avoid paying repeated LLM costs when two slightly different prompts ask the exact same thing?",
        "Semantic cache lookup checks cosine similarity above 0.96 against stored normalized prompt vectors before calling upstream.",
    ),
    (
        "sem-17",
        "index",
        "src/index/fallback.rs",
        "What happens on a tiny repository with only a few dozen notes where clustering would hurt accuracy?",
        "Below the 2,000-record threshold the engine bypasses approximate partitioning and executes an exact linear dot-product scan.",
    ),
    (
        "sem-18",
        "ops",
        "src/ops/migration.rs",
        "How can teammates safely inspect an archive created by an older version before upgrading its on-disk schema?",
        "Legacy v8 containers open read-only with full recall intact until the operator explicitly runs compaction to rewrite v9.",
    ),
    (
        "sem-19",
        "cli",
        "src/cli/worktree.rs",
        "Why do parallel git worktrees share the exact same team knowledge automatically without extra flags?",
        "Repository discovery resolves git-common-dir rather than the worktree checkout path so all worktrees point at one shared store.",
    ),
    (
        "sem-20",
        "provenance",
        "src/provenance/drift.rs",
        "How do we detect when a recorded engineering rule might be outdated because someone rewrote the source file?",
        "Staleness inspection compares each anchored path's latest git commit timestamp and content digest against the record timestamp.",
    ),
    (
        "sem-21",
        "api",
        "src/api/idempotency.rs",
        "What keeps flaky mobile networks from charging a customer twice when a checkout request retries?",
        "Mutating payment endpoints require a client-generated UUID idempotency key persisted in a 24-hour deduplication table.",
    ),
    (
        "sem-22",
        "ci",
        "src/ci/supplychain.rs",
        "How can downstream users cryptographically verify that a downloaded CLI binary came from our official build?",
        "Release automation signs every target binary with GitHub OIDC SLSA build-provenance attestations checked by install.sh.",
    ),
    (
        "sem-23",
        "storage",
        "src/storage/lazy_turns.rs",
        "How does opening a 40,000-turn archive stay under 30 milliseconds instead of decrypting every historical chat?",
        "Thread turn rows carry a v9 thread-hash index column so cold startup skips turn decryption until a specific thread is queried.",
    ),
    (
        "sem-24",
        "search",
        "src/search/budget.rs",
        "How do we prevent verbose recall outputs from blowing up the prompt window on small local models?",
        "Budgeted retrieval accepts a strict max_bytes cap and stops packing additional hits cleanly at record boundaries.",
    ),
    (
        "sem-25",
        "hooks",
        "src/hooks/privacy_tier.rs",
        "Why will editing a file referenced only by an unconfirmed private note never emit an edit banner?",
        "PreToolUse guardrails index only team/public confirmed Fact records and ignore hypotheses, unconfirmed notes, and private entries.",
    ),
]


# ---------------------------------------------------------------------------
# 3. 25 Exact Identifier / Symbol Queries
#    Each entry: (doc_id, subsystem, symbol, query, memory_text)
# ---------------------------------------------------------------------------

_EXACT_IDENTIFIERS: List[Tuple[str, str, str, str, str]] = [
    ("id-01", "search", "RB-024.2", "What did RB-024.2 fix in the codebase?", "Finding RB-024.2 fixed dedupe candidate pair ordering and dry-run preview determinism."),
    ("id-02", "sync", "MNSYNC1", "What is the binary magic header MNSYNC1 used for?", "Encrypted sync change-set files start with the 7-byte ASCII magic header MNSYNC1 followed by format version and nonce."),
    ("id-03", "ui", "compute_preview_hash", "Where is compute_preview_hash called and what does it protect?", "The function compute_preview_hash hashes rendered inspector payloads to guard stale UI confirm actions."),
    ("id-04", "hooks", "hook.guardrail-refs", "What format is stored in sidecar note hook.guardrail-refs?", "Sidecar note hook.guardrail-refs stores a single-line 'v1 <stamp> <bloom_hex>' Bloom filter of confirmed ref paths."),
    ("id-05", "index", "V9_INDEX_LAYOUT", "What integer value does V9_INDEX_LAYOUT have in v0.19+?", "Constant V9_INDEX_LAYOUT equals 2, selecting flat little-endian partition-major IVF+PQ arrays."),
    ("id-06", "storage", "ERR_WAL_TAIL_CRC", "When is ERR_WAL_TAIL_CRC raised during recovery?", "Error code ERR_WAL_TAIL_CRC fires when a truncated WAL tail fails Castagnoli CRC32C verification and triggers safe rollback."),
    ("id-07", "hooks", "TURN_GATE_SECS", "How many seconds is TURN_GATE_SECS set to for rate-limited editors?", "Constant TURN_GATE_SECS is 30 seconds, throttling Cursor and Antigravity hook turns between sidecar stamp checks."),
    ("id-08", "security", "KEYCHAIN_SERVICE_ID", "What service string does KEYCHAIN_SERVICE_ID register on macOS?", "Constant KEYCHAIN_SERVICE_ID registers keys under 'io.github.toarchkumar.mnemo' in the macOS login Keychain."),
    ("id-09", "search", "KwNormalization::CalibratedFallback", "Why does embedderless Stage 2 why recall use KwNormalization::CalibratedFallback?", "Using KwNormalization::CalibratedFallback prevents single-hit BM25 scores from saturating to 1.0 when no embedder is attached."),
    ("id-10", "provenance", "MNEMO_META_CONFIRMED_VIA", "Which values are valid for MNEMO_META_CONFIRMED_VIA?", "Metadata key MNEMO_META_CONFIRMED_VIA accepts only 'cli', 'mcp', 'inspect', 'commit_trailer', or 'api'."),
    ("id-11", "mcp", "FEDERATED_FRAMING", "When does MCP why wrap output in FEDERATED_FRAMING?", "Constant FEDERATED_FRAMING prefixes federated recall and federated why responses whenever attached brains participate."),
    ("id-12", "storage", "ROW_KIND_TURN", "What row flag value identifies archived turns via ROW_KIND_TURN?", "Catalog row tag ROW_KIND_TURN lets consolidation_activity pre-filter turns in memory before decrypting any payload page."),
    ("id-13", "provenance", "MNEMO_STOP_CONSOLIDATE", "What does setting MNEMO_STOP_CONSOLIDATE=1 enable?", "Environment variable MNEMO_STOP_CONSOLIDATE=1 opts into end-of-session stop hook consolidation advisories."),
    ("id-14", "cli", "MNEMO_PERSONAL_BRAIN", "How does MNEMO_PERSONAL_BRAIN override default personal brain lookup?", "Setting MNEMO_PERSONAL_BRAIN overrides ~/.mnemo/personal.mnemo and permits symlinked ancestor directories like macOS /tmp."),
    ("id-15", "provenance", "RB-026.1", "What confirmation invariant did RB-026.1 enforce?", "Audit fix RB-026.1 removed _mnemo.confirmed_* from CALLER_KEYS and made confirm_from_commit pre-validate all trailers atomically."),
    ("id-16", "search", "RB-026.2", "What recall defect did RB-026.2 resolve in why queries?", "Audit fix RB-026.2 treated bare repo file paths as explicit ref targets and indexed by_key by KeySlot."),
    ("id-17", "mcp", "RB-026.3", "What federated trust boundary did RB-026.3 harden?", "Audit fix RB-026.3 kept coordination sections primary-only and introduced status unknown_primary_attached_only."),
    ("id-18", "hooks", "RB-026.4", "What hot-path latency optimization did RB-026.4 introduce?", "Audit fix RB-026.4 added in-process project::toplevel_fast and project::head_sha_fast to eliminate git subprocess forks."),
    ("id-19", "ui", "RB-026.5", "What inspector gap did RB-026.5 fix for stale refs?", "Audit fix RB-026.5 passed repo stale_refs drift maps into inspect::load so ref-drifted memories show [Stale | drifted]."),
    ("id-20", "storage", "FMT-9e", "What on-disk optimization was shipped under FMT-9e?", "Feature FMT-9e added zstd turn compression and thread-hash lazy turn decoding inside the v9 catalog layout."),
    ("id-21", "crypto", "HKDF_INFO_PAGE_KEY", "What domain separation string does HKDF_INFO_PAGE_KEY use?", "Subkey derivation label HKDF_INFO_PAGE_KEY separates encrypted page keys from WAL and sync envelope keys."),
    ("id-22", "cli", "MNEMO_INSPECT_READ_ONLY", "What happens when MNEMO_INSPECT_READ_ONLY=1 is exported?", "Setting MNEMO_INSPECT_READ_ONLY=1 disables POST /api/confirm in mnemo inspect and returns HTTP 403."),
    ("id-23", "hooks", "MNEMO_GUARDRAIL_OFF", "How can a developer temporarily bypass PreToolUse guardrails via MNEMO_GUARDRAIL_OFF?", "Exporting MNEMO_GUARDRAIL_OFF=1 silences PreToolUse guardrail injection immediately without editing editor hook configs."),
    ("id-24", "provenance", "Mnemo-Ref:", "What git commit trailer syntax promotes facts via Mnemo-Ref:?", "Passing --from-commit scans git commit trailers matching 'Mnemo-Ref: <ulid|key>' and promotes only listed targets."),
    ("id-25", "sync", "LAW_CONVERGENCE_53", "What does verification tag LAW_CONVERGENCE_53 cover?", "Verification suite LAW_CONVERGENCE_53 proves commutativity, associativity, and idempotence across 53 Kani sync harnesses."),
]


# ---------------------------------------------------------------------------
# 4. Abstention Slice (13 unanchored negative targets + 13 real anchored files)
# ---------------------------------------------------------------------------

_UNANCHORED_TARGETS: List[Tuple[str, str]] = [
    ("src/billing/tax_calculator.rs", "Why was the EU VAT reverse-charge rule added in src/billing/tax_calculator.rs?"),
    ("src/ml/onnx_quantizer.rs", "What calibration dataset is used in src/ml/onnx_quantizer.rs?"),
    ("src/mobile/bluetooth_mesh.kt", "Why does src/mobile/bluetooth_mesh.kt use BLE 5.2 coded PHY?"),
    ("src/graphql/federation_router.ts", "Why did we split subgraph caching in src/graphql/federation_router.ts?"),
    ("src/video/av1_encoder.cpp", "What CRF preset was chosen in src/video/av1_encoder.cpp?"),
    ("src/payments/sepa_direct_debit.go", "Why does src/payments/sepa_direct_debit.go retry mandate polling after 48h?"),
    ("src/email/dkim_signer.py", "Why was RSA-4096 selected in src/email/dkim_signer.py?"),
    ("src/geo/h3_hexagon_grid.rs", "What H3 resolution is configured in src/geo/h3_hexagon_grid.rs?"),
    ("src/pdf/invoice_renderer.ts", "Why does src/pdf/invoice_renderer.ts embed Noto Sans subsets?"),
    ("src/audio/webrtc_jitter.rs", "What playout delay cap is set in src/audio/webrtc_jitter.rs?"),
    ("src/search/phonetic_metaphone.rs", "Why was Double Metaphone enabled in src/search/phonetic_metaphone.rs?"),
    ("src/iot/mqtt_broker_bridge.go", "Why does src/iot/mqtt_broker_bridge.go pin QoS 1 on telemetry topics?"),
    ("src/compliance/hipaa_baa_export.py", "What retention policy is enforced in src/compliance/hipaa_baa_export.py?"),
]

# 13 real anchored confirmed files (taken from the first 13 decision chains!)
_ANCHORED_CHAIN_INDICES: Tuple[int, ...] = tuple(range(13))


# ---------------------------------------------------------------------------
# 5. Extra Realistic Background Engineering Memories (to reach >= 340 live records)
# ---------------------------------------------------------------------------

_SUBSYSTEM_TOPICS: List[Tuple[str, List[str], List[str]]] = [
    (
        "auth",
        ["oauth2 pkce flow", "session cookie samesite", "mfa totp skew", "api key prefix", "rbac role matrix", "jwks cache ttl", "mtls client cert", "csrf double submit"],
        ["src/auth/pkce.rs", "src/auth/cookies.rs", "src/auth/totp.rs", "src/auth/apikeys.rs"],
    ),
    (
        "storage",
        ["page freelist bitmap", "btree leaf split", "wal checkpoint threshold", "mmap alignment guard", "header magic version", "catalog row flags", "compaction temp file", "crc32c hardware dispatch"],
        ["src/storage/freelist.rs", "src/storage/pages.rs", "src/storage/header.rs", "src/storage/compact.rs"],
    ),
    (
        "sync",
        ["delta batch framing", "replica cursor watermark", "tombstone gc epoch", "conflict copy naming", "envelope aad binding", "folder poll jitter", "causal clock tiebreak", "partial sync resume"],
        ["src/sync/delta.rs", "src/sync/cursor.rs", "src/sync/conflict.rs", "src/sync/gc.rs"],
    ),
    (
        "cli",
        ["ansi color tty detection", "narrow terminal wrap", "exit code contract", "shell completion gen", "stdin json streaming", "relative path resolution", "flag deprecation alias", "progress spinner throttle"],
        ["src/cli/format.rs", "src/cli/args.rs", "src/cli/exit.rs", "src/cli/tty.rs"],
    ),
    (
        "api",
        ["circuit breaker half-open", "request timeout budget", "gzip response threshold", "pagination cursor hmac", "cors allowlist origin", "healthcheck readiness probe", "structured error envelope", "graceful sigterm drain"],
        ["src/api/circuit.rs", "src/api/timeout.rs", "src/api/cors.rs", "src/api/health.rs"],
    ),
    (
        "cache",
        ["lru doubly linked ring", "ttl jitter spread", "negative cache entry", "cache stampede singleflight", "memory pressure watermark", "key hash collision guard", "warm preload manifest", "eviction metrics counter"],
        ["src/cache/lru.rs", "src/cache/ttl.rs", "src/cache/singleflight.rs", "src/cache/metrics.rs"],
    ),
    (
        "observability",
        ["structured json log span", "p99 histogram bucket", "traceparent propagation", "slow query threshold", "redacted error context", "disk space alert margin", "open fd gauge", "lock contention timer"],
        ["src/obs/logging.rs", "src/obs/metrics.rs", "src/obs/tracing.rs", "src/obs/alerts.rs"],
    ),
    (
        "deployment",
        ["immutable container digest", "canary 5 percent rollout", "blue-green dns switch", "rollback artifact pin", "seccomp syscall profile", "readonly root filesystem", "nonroot uid 65532", "startup probe grace"],
        ["deploy/canary.yaml", "deploy/seccomp.json", "deploy/rollback.sh", "deploy/health.yaml"],
    ),
    (
        "crypto",
        ["aes-256-gcm nonce counter", "hkdf salt length", "argon2 lane tuning", "constant-time tag compare", "x25519 ephemeral exchange", "ed25519 batch verify", "random csprng entropy", "aad version binding"],
        ["src/crypto/aead.rs", "src/crypto/hkdf.rs", "src/crypto/rng.rs", "src/crypto/verify.rs"],
    ),
    (
        "index",
        ["kmeans centroid init", "pq subspace codebook", "n_probe latency curve", "rerank exact window", "centroid drift rebuild", "posting list compression", "recall@10 calibration", "empty partition skip"],
        ["src/index/kmeans.rs", "src/index/pq.rs", "src/index/rerank.rs", "src/index/calibrate.rs"],
    ),
    (
        "ci",
        ["msrv 1.94 lock check", "windows path separator test", "macos arm64 wheel build", "fuzz corpus seed minimizer", "shellcheck posix strict", "sbom spdx generation", "slsa level 3 attestation", "clippy all-targets deny"],
        [".github/workflows/ci.yml", ".github/workflows/release.yml", "scripts/check_msrv.sh", "scripts/fuzz.sh"],
    ),
    (
        "hooks",
        ["claude code stdin schema", "cursor posttooluse throttle", "antigravity preinvocation", "codex cli notify payload", "devin desktop hook path", "sidecar bloom bitset", "session cap counter", "escape hatch env check"],
        ["src/hooks/claude.rs", "src/hooks/cursor.rs", "src/hooks/codex.rs", "src/hooks/sidecar.rs"],
    ),
]

_BG_TEMPLATES: Tuple[str, ...] = (
    "Engineering note ({sub}): {topic} is configured in {ref} with deterministic bounds ({param}={val}) verified under integration test suite #{idx}.",
    "Operational invariant ({sub}): during incident review INC-{inc}, team documented {topic} in {ref} to keep retry overhead under {val}ms.",
    "Design guideline ({sub}): {topic} in {ref} avoids global mutable state and enforces strict cap {param}={val} across concurrent workers.",
)

_HYPOTHESIS_SPECS: List[Tuple[str, str, str]] = [
    ("hyp-01", "src/experiments/mmap_prefetch.rs", "Hypothesis: madvise WILLNEED on index pages might shave 1.5ms off cold search on NVMe drives."),
    ("hyp-02", "src/experiments/simd_dot.rs", "Hypothesis: NEON f16 dot-product intrinsics could speed up 10K linear scans by ~25% on Apple Silicon."),
    ("hyp-03", "src/experiments/zstd_dict.rs", "Hypothesis: training a 32KB zstd dictionary over tool turns might improve compression ratio by 15%."),
    ("hyp-04", "src/experiments/wal_group_commit.rs", "Hypothesis: 2ms group-commit batching could cut fsync count during multi-agent bursts."),
    ("hyp-05", "src/experiments/bm25_k1.rs", "Hypothesis: lowering BM25 k1 from 1.2 to 0.9 might reduce bias toward repetitive log snippets."),
    ("hyp-06", "src/experiments/bloom_bits.rs", "Hypothesis: increasing guardrail Bloom filter from 2048 to 4096 bits reduces false positives at >200 refs."),
    ("hyp-07", "src/experiments/page_size_16k.rs", "Hypothesis: 16KB encrypted pages could cut AEAD tag overhead on large transcript archives."),
    ("hyp-08", "src/experiments/hybrid_rrf_k.rs", "Hypothesis: tuning RRF smoothing constant k=45 vs k=60 may lift exact-symbol MRR slightly."),
    ("hyp-09", "src/experiments/cache_lfu.rs", "Hypothesis: TinyLFU admission filter might outperform plain LRU on skewed recall traffic."),
    ("hyp-10", "src/experiments/lazy_bm25.rs", "Hypothesis: deferring BM25 posting decode until keyword queries could trim cold open RAM by 2MB."),
    ("hyp-11", "src/experiments/async_flush.rs", "Hypothesis: background compaction staging in a temp directory could keep UI latency flat."),
    ("hyp-12", "src/experiments/delta_batch_cap.rs", "Hypothesis: capping sync change-sets at 512 records keeps cloud folder sync latency predictable."),
]


def build_track_a_corpus(seed: int = DEFAULT_SEED, smoke: bool = False) -> TrackACorpus:
    """Build the deterministic Track A SWE Memory & Decision Provenance corpus.

    - `smoke=False` (`--full`): ~340+ live memories (~400 total incl. superseded),
      100 labeled queries across all 4 slices, 300 archived turns (240 marker-only).
    - `smoke=True` (`--smoke`): compact ~80 live memories, 32 labeled queries across
      all 4 slices, 60 archived turns (48 marker-only) so CI runs in <15s.
    """
    rng = random.Random(seed)
    records: List[MemoryRecord] = []
    queries: List[EvalQuery] = []
    repo_files_set = set()

    n_chains = 8 if smoke else len(_DECISION_CHAINS)
    n_sem = 8 if smoke else len(_SEMANTIC_PARAPHRASES)
    n_id = 8 if smoke else len(_EXACT_IDENTIFIERS)
    n_unanchored = 4 if smoke else len(_UNANCHORED_TARGETS)
    n_anchored = 4 if smoke else len(_ANCHORED_CHAIN_INDICES)
    n_hyps = 4 if smoke else len(_HYPOTHESIS_SPECS)
    n_bg_target = 48 if smoke else 260
    n_turns = 60 if smoke else 300

    # 1. Insert multi-revision keyed decision chains chronologically.
    chain_latest_ids: List[str] = []
    chain_stale_ids: List[List[str]] = []
    chain_refs: List[str] = []

    for ci in range(n_chains):
        key, sub, ref_file, q_text, versions = _DECISION_CHAINS[ci]
        repo_files_set.add(ref_file)
        chain_refs.append(ref_file)
        stale_for_chain: List[str] = []
        v_ids = [f"chain-{ci:02d}-v{vi + 1}" for vi in range(len(versions))]
        for vi, text in enumerate(versions):
            is_last = vi == len(versions) - 1
            rec = MemoryRecord(
                doc_id=v_ids[vi],
                content=text,
                memory_type="semantic",
                key=key,
                refs=(ref_file,),
                epistemic="fact" if is_last else None,
                confirmed=is_last,
                is_superseded=not is_last,
                superseded_by=v_ids[vi + 1] if not is_last else None,
                subsystem=sub,
                day_offset=vi * 15 + (ci % 7),
            )
            records.append(rec)
            if not is_last:
                stale_for_chain.append(v_ids[vi])
        chain_latest_ids.append(v_ids[-1])
        chain_stale_ids.append(stale_for_chain)
        queries.append(
            EvalQuery(
                query_id=f"q-sup-{ci:02d}",
                slice_name="decision_supersession",
                query=q_text,
                relevant_ids=(v_ids[-1],),
                stale_ids=tuple(stale_for_chain),
                target_ref=ref_file,
            )
        )

    # 2. Insert semantic paraphrase targets (confirmed facts anchored to files).
    for si in range(n_sem):
        doc_id, sub, ref_file, q_text, m_text = _SEMANTIC_PARAPHRASES[si]
        repo_files_set.add(ref_file)
        records.append(
            MemoryRecord(
                doc_id=doc_id,
                content=m_text,
                memory_type="semantic",
                key=f"arch.{doc_id}",
                refs=(ref_file,),
                epistemic="fact",
                confirmed=True,
                subsystem=sub,
                day_offset=30 + (si % 20),
            )
        )
        queries.append(
            EvalQuery(
                query_id=f"q-sem-{si:02d}",
                slice_name="semantic_paraphrase",
                query=q_text,
                relevant_ids=(doc_id,),
                target_ref=ref_file,
            )
        )

    # 3. Insert exact identifier/symbol targets.
    for ii in range(n_id):
        doc_id, sub, _sym, q_text, m_text = _EXACT_IDENTIFIERS[ii]
        records.append(
            MemoryRecord(
                doc_id=doc_id,
                content=m_text,
                memory_type="semantic",
                key=f"ref.{doc_id}",
                epistemic="fact",
                confirmed=True,
                subsystem=sub,
                day_offset=40 + (ii % 15),
            )
        )
        queries.append(
            EvalQuery(
                query_id=f"q-id-{ii:02d}",
                slice_name="exact_identifier",
                query=q_text,
                relevant_ids=(doc_id,),
            )
        )

    # 4. Insert explicit [Hypothesis] records (anchored to files, unconfirmed).
    for hi in range(n_hyps):
        doc_id, ref_file, m_text = _HYPOTHESIS_SPECS[hi]
        repo_files_set.add(ref_file)
        records.append(
            MemoryRecord(
                doc_id=doc_id,
                content=m_text,
                memory_type="episodic",
                key=f"experiment.{doc_id}",
                refs=(ref_file,),
                epistemic="hypothesis",
                confirmed=False,
                subsystem="experiments",
                day_offset=55 + hi,
            )
        )

    # 5. Insert realistic background engineering notes (makes search non-trivial).
    params = ["max_retries", "window_ms", "batch_limit", "pool_size", "ttl_secs", "budget_kb"]
    for bi in range(n_bg_target):
        sub, topics, refs = _SUBSYSTEM_TOPICS[bi % len(_SUBSYSTEM_TOPICS)]
        topic = topics[(bi // len(_SUBSYSTEM_TOPICS)) % len(topics)]
        ref_file = refs[bi % len(refs)]
        repo_files_set.add(ref_file)
        tmpl = _BG_TEMPLATES[bi % len(_BG_TEMPLATES)]
        param = params[rng.randrange(len(params))]
        val = rng.choice([8, 16, 32, 64, 128, 250, 500, 1024, 4096])
        inc = 1000 + bi * 7 + rng.randrange(5)
        text = tmpl.format(sub=sub, topic=topic, ref=ref_file, param=param, val=val, idx=bi + 1, inc=inc)
        records.append(
            MemoryRecord(
                doc_id=f"bg-{bi:03d}",
                content=text,
                memory_type="procedural" if bi % 3 == 0 else "semantic",
                key=f"note.{sub}.{bi:03d}",
                refs=(),
                epistemic=None,
                confirmed=False,
                subsystem=sub,
                day_offset=10 + (bi % 45),
            )
        )

    # 6. Abstention slice: paired unanchored negative targets + real anchored confirmed targets.
    for ui in range(n_unanchored):
        ref_file, q_text = _UNANCHORED_TARGETS[ui]
        repo_files_set.add(ref_file)  # exists in repo, but ZERO memories anchor it!
        queries.append(
            EvalQuery(
                query_id=f"q-abs-neg-{ui:02d}",
                slice_name="abstention",
                query=q_text,
                relevant_ids=(),
                is_abstention_target=True,
                is_anchored_target=False,
                target_ref=ref_file,
            )
        )
    for ai in range(n_anchored):
        ci = _ANCHORED_CHAIN_INDICES[ai]
        ref_file = chain_refs[ci]
        queries.append(
            EvalQuery(
                query_id=f"q-abs-pos-{ai:02d}",
                slice_name="abstention",
                query=f"Why is {ref_file} designed this way?",
                relevant_ids=(chain_latest_ids[ci],),
                is_abstention_target=False,
                is_anchored_target=True,
                target_ref=ref_file,
            )
        )

    # Sort records chronologically by day_offset while preserving per-key revision order!
    indexed = list(enumerate(records))
    indexed.sort(key=lambda pair: (pair[1].day_offset, pair[0]))
    ordered_records = [r for _, r in indexed]

    # 7. Generate archived session turns (80% marker-only boilerplate, 20% substantive).
    marker_payloads = [
        "[thinking]",
        "[tool_use name=read_file]",
        "[tool_result ok, 128 bytes]",
        "[tool_use name=grep_search]",
        "[tool_use name=Bash]",
    ]
    substantive_payloads = [
        "Investigated WAL tail recovery checksum edge case and verified zero data loss after simulated crash.",
        "Compared Ed25519 offline verification latency against RSA-2048 JWKS polling under 500 concurrent requests.",
        "Confirmed Argon2id 64 MiB parameters keep unlock under 40ms on Apple Silicon while raising brute-force cost.",
        "Reviewed PreToolUse Bloom filter sizing to keep unanchored file no-op checks under 5ms with zero git forks.",
        "Audited federated recall framing so external read-only attachments never override primary repository facts.",
    ]
    turns: List[TurnRecord] = []
    for ti in range(n_turns):
        is_marker = (ti % 5) != 0  # exactly 80% marker-only!
        thread_id = f"bench-session-{ti // 30:02d}"
        content = (
            marker_payloads[ti % len(marker_payloads)]
            if is_marker
            else f"{substantive_payloads[ti % len(substantive_payloads)]} (turn #{ti})"
        )
        turns.append(
            TurnRecord(
                thread_id=thread_id,
                turn_id=f"t-{ti:04d}",
                role="assistant" if ti % 2 else "user",
                content=content,
                is_marker=is_marker,
            )
        )

    return TrackACorpus(
        seed=seed,
        mode="smoke" if smoke else "full",
        records=ordered_records,
        queries=queries,
        turns=turns,
        repo_files=sorted(repo_files_set),
    )
