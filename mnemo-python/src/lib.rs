//! Python bindings for Mnemo, the encrypted single-file agent-memory engine.
//!
//! This crate is a thin PyO3 adapter over the `mnemo` Rust core (imported here
//! as `mnemo_core`). It exposes one module-level function, [`open`], and one
//! class, [`Mnemo`]; everything else is plain method delegation plus
//! conversion between Rust and Python value types.
//!
//! From Python:
//!
//! ```python
//! import mnemo
//! db = mnemo.open("agent.mnemo", "passphrase", dimensions=4)
//! db.remember("the user likes tea", "semantic", [0.1, 0.2, 0.3, 0.4])
//! hits = db.recall([0.1, 0.2, 0.3, 0.4], top_k=5)
//! db.close()
//! ```

// Many methods chain `?` on helper calls that already return `PyResult<_>`
// (e.g. `parse_type(s)?`, `parse_id(s)?`, `key.extract::<String>()?`). When
// the inner and outer error types are both `PyErr`, `?` desugars to
// `<PyErr as From<PyErr>>::from`, the no-op blanket identity impl. Clippy
// ≥1.95 flags every such site as `useless_conversion` and reports the
// diagnostic on the function return type, which is misleading: the
// conversion is part of `?`'s sugar, not user code we can remove. Rewriting
// each call site to `match` would add noise without changing semantics.
#![allow(clippy::useless_conversion)]

use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use mnemo_core::{
    CacheBudget, CacheFlushPolicy, CommitBatch, CommitReport, Embedder, EmbedderIdentity,
    EssenceOp, EssenceOpKind, EssenceScope as CoreEssenceScope, EssenceSection,
    Filter as CoreFilter, KdfParams, KeyedMemory, Memory, MemoryPatch, MemoryType, Metric,
    Mnemo as Core, MnemoConfig, RecallRequest, Scope, SharedMnemo, SharedOptions, ThreadTurn,
    TurnPolicy, Ulid, WriteOutcome,
};

// --- error / value conversion -------------------------------------------

/// v0.13.1 (RB-003.8 item 3): the engine's errors as Python exception
/// types. `MnemoError` subclasses `RuntimeError`, so code that catches
/// `RuntimeError` (every error was one before) keeps working.
// PyO3 0.22's `create_exception!` checks a `gil-refs` cfg this crate
// doesn't declare.
#[allow(unexpected_cfgs)]
mod exc {
    use pyo3::exceptions::PyRuntimeError;
    pyo3::create_exception!(
        mnemo_engine,
        MnemoError,
        PyRuntimeError,
        "Base class of every error the engine raises (a RuntimeError)."
    );
    pyo3::create_exception!(
        mnemo_engine,
        FormatTooOldError,
        MnemoError,
        "The file predates v9: a v8 file opens only read-only; run `mnemo compact` to convert it."
    );
    pyo3::create_exception!(
        mnemo_engine,
        UnsupportedVersionError,
        MnemoError,
        "The file comes from a newer engine than this one."
    );
    pyo3::create_exception!(
        mnemo_engine,
        EmbedderMismatchError,
        MnemoError,
        "The embedder given isn't the one the file's vectors came from."
    );
    pyo3::create_exception!(
        mnemo_engine,
        WrongPassphraseError,
        MnemoError,
        "The passphrase or key doesn't open this file."
    );
    pyo3::create_exception!(
        mnemo_engine,
        LockedError,
        MnemoError,
        "Another handle holds the file's lock."
    );
    pyo3::create_exception!(
        mnemo_engine,
        ReadOnlyError,
        MnemoError,
        "A write on a read-only handle."
    );
    pyo3::create_exception!(
        mnemo_engine,
        NeedsWriteOpenError,
        MnemoError,
        "The file has pending work a read-only open can't finish."
    );
    pyo3::create_exception!(
        mnemo_engine,
        CorruptError,
        MnemoError,
        "A page or the header failed its integrity check: corrupt or tampered."
    );
    pyo3::create_exception!(
        mnemo_engine,
        NotAMnemoFileError,
        MnemoError,
        "The file isn't a .mnemo database."
    );
    pyo3::create_exception!(
        mnemo_engine,
        NotFoundError,
        MnemoError,
        "No memory with that id."
    );
    pyo3::create_exception!(
        mnemo_engine,
        DimensionMismatchError,
        MnemoError,
        "A vector of the wrong width for this file."
    );
    pyo3::create_exception!(
        mnemo_engine,
        InvalidArgumentError,
        MnemoError,
        "An argument the engine refused."
    );
    pyo3::create_exception!(
        mnemo_engine,
        CancelledError,
        MnemoError,
        "A shared-mode call was cancelled while it waited for the file's lock; nothing changed."
    );
    pyo3::create_exception!(
        mnemo_engine,
        UnsupportedError,
        MnemoError,
        "Not supported here: shared mode on a network or synced folder, or an explicit file-wide setting on a shared handle."
    );
    pyo3::create_exception!(
        mnemo_engine,
        MaybeStoredError,
        MnemoError,
        "A shared-mode write failed after its commit point: it may be in the file. Check before retrying."
    );
    pyo3::create_exception!(
        mnemo_engine,
        ReplacedError,
        MnemoError,
        "The file at the handle's path is no longer the one it opened (another file renamed over it, or it was moved or removed); nothing was written. `shared` is True in a shared-mode write, where calling again is safe and the next call follows the new file."
    );
    pyo3::create_exception!(
        mnemo_engine,
        ReplacedDuringWriteError,
        MnemoError,
        "The file was replaced at its path during a shared-mode write; the write isn't in the file now there."
    );
}

/// REKEY-1: a rekey that succeeded but couldn't scrub every copy of the
/// old key wrap says so as a `RuntimeWarning` (the new secret is in force).
/// RB-005.3: the rekey has already happened, so the warning never becomes
/// the call's failure. Where warnings are errors (`-W error`), the
/// exception goes to `sys.unraisablehook` and the call returns normally.
fn warn_rekey_cleanup(py: Python<'_>, left: Option<&str>) {
    if let Some(left) = left {
        let msg = format!(
            "rekey succeeded, but part of the old key wrap's cleanup failed ({left}); \
             to be sure the old secret opens nothing, compact the file (compact_file)"
        );
        if let Err(e) = PyErr::warn_bound(
            py,
            &py.get_type_bound::<pyo3::exceptions::PyRuntimeWarning>(),
            &msg,
            1,
        ) {
            e.write_unraisable_bound(py, None);
        }
    }
}

/// HOOKS-1 test hook, in the test wheel only (`dev-hooks`): fail the
/// `n`th engine write from now on this thread (`0` is the next one, a
/// negative value disarms). One-shot, like `mnemo_engine::__failpoints`.
#[cfg(feature = "dev-hooks")]
#[pyfunction]
fn _dev_set_writes_until_fail(n: i64) {
    mnemo_core::__failpoints::set_writes_until_fail(n)
}

/// HOOKS-1 test hook (`dev-hooks`): on this thread's next shared-mode write,
/// right after its commit, rename `src` over `dest` (as an older compactor
/// would), so the write raises `ReplacedDuringWriteError`.
#[cfg(feature = "dev-hooks")]
#[pyfunction]
fn _dev_rename_after_next_shared_commit(src: String, dest: String) {
    mnemo_core::__failpoints::after_next_shared_commit(move || {
        let _ = std::fs::rename(&src, &dest);
    })
}

/// HOOKS-1 test hook (`dev-hooks`): on this thread's next shared-mode
/// write, after the window's closure and before its commit, rename `src`
/// over `dest`, so the write raises `ReplacedError` with `shared` set.
#[cfg(feature = "dev-hooks")]
#[pyfunction]
fn _dev_rename_before_next_shared_commit(src: String, dest: String) {
    mnemo_core::__failpoints::before_next_shared_commit(move || {
        let _ = std::fs::rename(&src, &dest);
    })
}

/// Map a core error onto its Python exception type (the message is the
/// engine's, unchanged).
fn to_py(e: mnemo_core::MnemoError) -> PyErr {
    use mnemo_core::MnemoError as E;
    let msg = e.to_string();
    match e {
        E::FormatTooOld { .. } => exc::FormatTooOldError::new_err(msg),
        E::UnsupportedVersion(_) => exc::UnsupportedVersionError::new_err(msg),
        E::EmbedderMismatch { .. } => exc::EmbedderMismatchError::new_err(msg),
        E::WrongPassphrase => exc::WrongPassphraseError::new_err(msg),
        E::Locked { .. } => exc::LockedError::new_err(msg),
        E::ReadOnly | E::ReadOnlyAttachment { .. } => exc::ReadOnlyError::new_err(msg),
        E::NeedsWriteOpen { .. } => exc::NeedsWriteOpenError::new_err(msg),
        E::PageAuthFailed(_) | E::HeaderChecksum | E::HeaderTampered => {
            exc::CorruptError::new_err(msg)
        }
        E::BadMagic => exc::NotAMnemoFileError::new_err(msg),
        E::NotFound(_) => exc::NotFoundError::new_err(msg),
        E::DimensionMismatch { .. } => exc::DimensionMismatchError::new_err(msg),
        E::Invalid(_) | E::PinnedOverflow { .. } => exc::InvalidArgumentError::new_err(msg),
        E::Cancelled => exc::CancelledError::new_err(msg),
        E::Unsupported(_) => exc::UnsupportedError::new_err(msg),
        E::MaybeStored(_) => exc::MaybeStoredError::new_err(msg),
        E::ReplacedDuringWrite { .. } => exc::ReplacedDuringWriteError::new_err(msg),
        // RB-008.3: its own class, with `shared` set, since the shared one
        // is the error whose advice is "call again".
        E::Replaced { shared, .. } => {
            let err = exc::ReplacedError::new_err(msg);
            Python::with_gil(|py| {
                // Setting an attribute on a fresh exception instance can't
                // fail in practice; if it did, the error still has its
                // class and message.
                let _ = err.value_bound(py).setattr("shared", shared);
            });
            err
        }
        _ => exc::MnemoError::new_err(msg),
    }
}

/// Phase 12.6: parse a Python filter dict into a core [`CoreFilter`].
///
/// Shape (same as the MCP tool):
/// ```python
/// filter={
///     "session_id": "sess-1",
///     "metadata": {
///         "area": "onboarding",                 # equality
///         "tag":  {"$in": ["a", "b"]},
///         "notes": {"$exists": True},
///         "score": {"$gte": 5, "$lte": 10},
///     },
/// }
/// ```
fn filter_from_py_dict(d: &Bound<'_, PyDict>) -> PyResult<CoreFilter> {
    let mut f = CoreFilter::default();
    if let Some(v) = d.get_item("session_id")? {
        let s: String = v.extract()?;
        f = f.with_session(s);
    }
    if let Some(meta) = d.get_item("metadata")? {
        let meta: Bound<'_, PyDict> = meta
            .downcast_into::<PyDict>()
            .map_err(|_| PyTypeError::new_err("filter.metadata must be a dict"))?;
        for (k, v) in meta.iter() {
            let key: String = k.extract()?;
            // Nested operator dict? Extract and dispatch.
            if let Ok(op_dict) = v.downcast::<PyDict>() {
                let mut saw_known = false;
                let mut min: Option<f64> = None;
                let mut max: Option<f64> = None;
                let mut range_pending = false;
                for (ok, ov) in op_dict.iter() {
                    let op: String = ok.extract()?;
                    match op.as_str() {
                        "$exists" => {
                            saw_known = true;
                            let b: bool = ov.extract()?;
                            if b {
                                f = f.metadata_exists(key.clone());
                            } else {
                                return Err(PyValueError::new_err(format!(
                                    "filter.metadata.{key}.$exists=False isn't supported; \
                                     drop the term instead"
                                )));
                            }
                        }
                        "$in" => {
                            saw_known = true;
                            let v_json = py_to_json(&ov)?;
                            let arr = match v_json {
                                serde_json::Value::Array(a) => a,
                                _ => {
                                    return Err(PyValueError::new_err(format!(
                                        "filter.metadata.{key}.$in must be a list"
                                    )));
                                }
                            };
                            f = f.metadata_in(key.clone(), arr);
                        }
                        "$gte" => {
                            saw_known = true;
                            range_pending = true;
                            min = Some(ov.extract()?);
                        }
                        "$lte" => {
                            saw_known = true;
                            range_pending = true;
                            max = Some(ov.extract()?);
                        }
                        other => {
                            return Err(PyValueError::new_err(format!(
                                "filter.metadata.{key}: unknown operator '{other}' \
                                 (want $exists, $in, $gte, $lte)"
                            )));
                        }
                    }
                }
                if range_pending {
                    f = f.metadata_range(key.clone(), min, max);
                }
                if !saw_known {
                    // Empty operator dict — fall back to equality against
                    // an empty dict (unlikely but well-defined).
                    f = f.metadata_eq(key.clone(), py_to_json(&v)?);
                }
            } else {
                // Plain scalar / list / string → equality.
                f = f.metadata_eq(key.clone(), py_to_json(&v)?);
            }
        }
    }
    Ok(f)
}

/// Phase 12.7b: map `(thread, project)` kwargs to a [`CoreEssenceScope`].
/// Exactly one of `thread` and `project` must be set.
/// Phase 12.7c: parse the Python `batch` dict handed to
/// `db.commit_deltas` into the core [`CommitBatch`].
fn parse_commit_batch(py: Python<'_>, batch: &Bound<'_, PyDict>) -> PyResult<CommitBatch> {
    let mut out = CommitBatch::default();

    if let Some(raw) = batch.get_item("facts")? {
        let facts: Vec<Bound<'_, PyDict>> = raw.extract()?;
        for (i, d) in facts.iter().enumerate() {
            let content: String = d
                .get_item("content")?
                .ok_or_else(|| {
                    PyValueError::new_err(format!("facts[{i}]: missing required key 'content'"))
                })?
                .extract()?;
            let memory_type_str: String = d
                .get_item("memory_type")?
                .ok_or_else(|| {
                    PyValueError::new_err(format!("facts[{i}]: missing required key 'memory_type'"))
                })?
                .extract()?;
            let memory_type = parse_type(&memory_type_str)?;
            // 12.7d: `vector` is optional. Without one (or with None) the
            // engine embeds `content` with the registered embedder, in the
            // same batched call as the rest of the batch.
            let vector: Vec<f32> = match d.get_item("vector")? {
                Some(v) if !v.is_none() => v.extract()?,
                _ => Vec::new(),
            };
            let mut mem = Memory::new(content, memory_type, vector);
            if let Some(v) = d.get_item("agent_id")? {
                mem = mem.with_agent(v.extract::<String>()?);
            }
            if let Some(v) = d.get_item("session_id")? {
                mem = mem.with_session(v.extract::<String>()?);
            }
            if let Some(v) = d.get_item("importance")? {
                mem = mem.with_importance(v.extract::<f32>()?);
            }
            let has_ttl = d.get_item("ttl_secs")?.is_some_and(|v| !v.is_none());
            let has_expires = d.get_item("expires")?.is_some_and(|v| !v.is_none());
            if has_ttl && has_expires {
                return Err(exc::InvalidArgumentError::new_err(format!(
                    "facts[{i}]: cannot set both 'ttl_secs' and 'expires'"
                )));
            }
            if let Some(v) = d.get_item("ttl_secs")? {
                if !v.is_none() {
                    let jv = py_to_json(&v)?;
                    let ttl = mnemo_core::parse_ttl_value(&format!("facts[{i}]"), "ttl_secs", &jv)
                        .map_err(to_py)?;
                    mem = mem.with_ttl(ttl);
                }
            } else if let Some(v) = d.get_item("expires")? {
                if !v.is_none() {
                    let jv = py_to_json(&v)?;
                    let ttl = mnemo_core::parse_ttl_value(&format!("facts[{i}]"), "expires", &jv)
                        .map_err(to_py)?;
                    mem = mem.with_ttl(ttl);
                }
            }
            if let Some(v) = d.get_item("shared")? {
                if v.extract::<bool>()? {
                    mem = mem.with_scope(Scope::Shared);
                }
            }
            if let Some(v) = d.get_item("metadata")? {
                let meta: Bound<'_, PyDict> = v.downcast_into()?;
                for (mk, mv) in meta.iter() {
                    mem.metadata
                        .insert(mk.extract::<String>()?, py_to_json(&mv)?);
                }
            }
            if let Some(v) = d.get_item("visibility")? {
                if !v.is_none() {
                    let vis: String = v.extract()?;
                    let fresh = fresh_keys(Some(vis), None, None)?;
                    mem.metadata.extend(fresh);
                }
            }
            if let Some(v) = d.get_item("review_by")? {
                if !v.is_none() {
                    let jv = py_to_json(&v)?;
                    let rb = mnemo_core::parse_timestamp_or_date(
                        &format!("facts[{i}]"),
                        "review_by",
                        &jv,
                    )
                    .map_err(to_py)?;
                    mem.metadata.insert(
                        mnemo_core::MNEMO_META_REVIEW_BY.into(),
                        serde_json::json!(rb),
                    );
                }
            }
            if let Some(v) = d.get_item("as_of")? {
                if !v.is_none() {
                    let jv = py_to_json(&v)?;
                    let ao =
                        mnemo_core::parse_timestamp_or_date(&format!("facts[{i}]"), "as_of", &jv)
                            .map_err(to_py)?;
                    mem.metadata
                        .insert(mnemo_core::MNEMO_META_AS_OF.into(), serde_json::json!(ao));
                }
            }
            if let Some(v) = d.get_item("refs")? {
                if !v.is_none() {
                    let refs: Vec<String> = v.extract()?;
                    let cleaned: Vec<serde_json::Value> = refs
                        .into_iter()
                        .map(|r| r.trim().to_string())
                        .filter(|r| !r.is_empty())
                        .map(serde_json::Value::String)
                        .collect();
                    if !cleaned.is_empty() {
                        mem.metadata.insert(
                            mnemo_core::MNEMO_META_REFS.into(),
                            serde_json::Value::Array(cleaned),
                        );
                    }
                }
            }
            if let Some(v) = d.get_item("links")? {
                if !v.is_none() {
                    let links: Vec<String> = v.extract()?;
                    let cleaned: Vec<serde_json::Value> = links
                        .into_iter()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .map(serde_json::Value::String)
                        .collect();
                    if !cleaned.is_empty() {
                        mem.metadata.insert(
                            mnemo_core::MNEMO_META_LINKS.into(),
                            serde_json::Value::Array(cleaned),
                        );
                    }
                }
            }
            if let Some(v) = d.get_item("epistemic")? {
                if !v.is_none() {
                    let ep: String = v.extract()?;
                    mem.metadata.insert(
                        mnemo_core::MNEMO_META_EPISTEMIC.into(),
                        serde_json::Value::String(ep),
                    );
                }
            }
            if let Some(v) = d.get_item("source_thread")? {
                if !v.is_none() {
                    let st: String = v.extract()?;
                    mem.metadata.insert(
                        mnemo_core::MNEMO_META_SOURCE_THREAD.into(),
                        serde_json::Value::String(st),
                    );
                }
            }
            if let Some(v) = d.get_item("source_turns")? {
                if !v.is_none() {
                    let turns_list: Vec<String> = v.extract()?;
                    let cleaned: Vec<serde_json::Value> = turns_list
                        .into_iter()
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                        .map(serde_json::Value::String)
                        .collect();
                    if !cleaned.is_empty() {
                        mem.metadata.insert(
                            mnemo_core::MNEMO_META_SOURCE_TURNS.into(),
                            serde_json::Value::Array(cleaned),
                        );
                    }
                }
            }
            let pinned_opt = d
                .get_item("pinned")?
                .filter(|v| !v.is_none())
                .map(|v| v.extract::<bool>())
                .transpose()?;
            let pin_scope_val = d
                .get_item("pin_scope")?
                .filter(|v| !v.is_none())
                .map(|v| v.extract::<String>())
                .transpose()?;
            if pinned_opt == Some(false) && pin_scope_val.is_some() {
                return Err(exc::InvalidArgumentError::new_err(format!(
                    "facts[{i}]: cannot set both pinned=False and non-null pin_scope"
                )));
            }
            apply_pin_opts(&mut mem, pinned_opt.unwrap_or(false), pin_scope_val)?;
            let key = d
                .get_item("key")?
                .filter(|v| !v.is_none())
                .map(|v| v.extract::<String>())
                .transpose()?;
            let confirm = d
                .get_item("confirm")?
                .filter(|v| !v.is_none())
                .map(|v| v.extract::<bool>())
                .transpose()?
                .unwrap_or(false);
            let confirmed_by = d
                .get_item("confirmed_by")?
                .filter(|v| !v.is_none())
                .map(|v| v.extract::<String>())
                .transpose()?;
            let confirmed_via = d
                .get_item("confirmed_via")?
                .filter(|v| !v.is_none())
                .map(|v| v.extract::<String>())
                .transpose()?;
            let mut km = KeyedMemory::new(mem, key);
            km.confirm = confirm;
            km.confirmed_by = confirmed_by;
            km.confirmed_via = confirmed_via;
            out.facts.push(km);
        }
    }

    if let Some(raw) = batch.get_item("essence_ops")? {
        let ops: Vec<Bound<'_, PyDict>> = raw.extract()?;
        for (i, d) in ops.iter().enumerate() {
            let kind_str: String = d
                .get_item("kind")?
                .ok_or_else(|| {
                    PyValueError::new_err(format!("essence_ops[{i}]: missing required key 'kind'"))
                })?
                .extract()?;
            let kind = match kind_str.as_str() {
                "add" => EssenceOpKind::Add,
                "append_timeline" => EssenceOpKind::AppendTimeline,
                "update" => EssenceOpKind::Update,
                "resolve" => EssenceOpKind::Resolve,
                "remove" => EssenceOpKind::Remove,
                other => {
                    return Err(PyValueError::new_err(format!(
                        "essence_ops[{i}]: unknown kind '{other}'"
                    )));
                }
            };
            let thread = d
                .get_item("thread")?
                .map(|v| v.extract::<String>())
                .transpose()?;
            let project = d
                .get_item("project")?
                .map(|v| v.extract::<bool>())
                .transpose()?
                .unwrap_or(false);
            let scope = match (thread, project) {
                (Some(t), false) => Some(CoreEssenceScope::Thread(t)),
                (None, true) => Some(CoreEssenceScope::Project),
                (None, false) => None,
                (Some(_), true) => {
                    return Err(PyValueError::new_err(format!(
                        "essence_ops[{i}]: can't set both 'thread' and 'project'"
                    )));
                }
            };
            let section = if let Some(v) = d.get_item("section")? {
                let s: String = v.extract()?;
                Some(EssenceSection::parse(&s).ok_or_else(|| {
                    PyValueError::new_err(format!("essence_ops[{i}]: unknown section '{s}'"))
                })?)
            } else {
                None
            };
            let id = if let Some(v) = d.get_item("id")? {
                let s: String = v.extract()?;
                Some(parse_id(&s)?)
            } else {
                None
            };
            let text = d
                .get_item("text")?
                .map(|v| v.extract::<String>())
                .transpose()?;
            let refs = d
                .get_item("refs")?
                .map(|v| v.extract::<Vec<String>>())
                .transpose()?;
            out.essence_ops.push(EssenceOp {
                kind,
                scope,
                section,
                id,
                text,
                refs,
            });
        }
    }

    if let Some(raw) = batch.get_item("turns")? {
        let turns: Vec<Bound<'_, PyDict>> = raw.extract()?;
        for (i, d) in turns.iter().enumerate() {
            let turn_id: String = d
                .get_item("turn_id")?
                .ok_or_else(|| {
                    PyValueError::new_err(format!("turns[{i}]: missing required key 'turn_id'"))
                })?
                .extract()?;
            let role: String = d
                .get_item("role")?
                .ok_or_else(|| {
                    PyValueError::new_err(format!("turns[{i}]: missing required key 'role'"))
                })?
                .extract()?;
            let content: String = d
                .get_item("content")?
                .ok_or_else(|| {
                    PyValueError::new_err(format!("turns[{i}]: missing required key 'content'"))
                })?
                .extract()?;
            let timestamp = d
                .get_item("timestamp")?
                .map(|v| v.extract::<i64>())
                .transpose()?;
            out.turns.push(ThreadTurn {
                turn_id,
                role,
                content,
                timestamp,
            });
        }
    }

    out.thread_id = batch
        .get_item("thread_id")?
        .map(|v| v.extract::<String>())
        .transpose()?;

    let policy = batch
        .get_item("turn_policy")?
        .map(|v| v.extract::<String>())
        .transpose()?
        .unwrap_or_else(|| "archive".to_string());
    out.turn_policy = match policy.as_str() {
        "archive" => TurnPolicy::Archive,
        "drop" => TurnPolicy::Drop,
        "expire_after" => {
            let ttl: i64 = batch
                .get_item("turn_policy_ttl")?
                .ok_or_else(|| {
                    PyValueError::new_err(
                        "turn_policy='expire_after' requires 'turn_policy_ttl' (seconds)",
                    )
                })?
                .extract()?;
            TurnPolicy::ExpireAfter(ttl)
        }
        other => {
            return Err(PyValueError::new_err(format!(
                "unknown turn_policy '{other}'"
            )));
        }
    };

    out.event_id = batch
        .get_item("event_id")?
        .filter(|v| !v.is_none())
        .map(|v| v.extract::<String>())
        .transpose()?;
    out.commit_message = match batch.get_item("commit_message")?.filter(|v| !v.is_none()) {
        Some(v) => Some(v.extract::<String>()?),
        None => batch
            .get_item("message")?
            .filter(|v| !v.is_none())
            .map(|v| v.extract::<String>())
            .transpose()?,
    };
    out.dry_run = batch
        .get_item("dry_run")?
        .filter(|v| !v.is_none())
        .map(|v| v.extract::<bool>())
        .transpose()?
        .unwrap_or(false);

    let _ = py;
    Ok(out)
}

fn commit_report_to_dict(py: Python<'_>, r: &CommitReport) -> PyResult<PyObject> {
    let out = PyDict::new_bound(py);
    out.set_item("facts_added", r.facts_added)?;
    out.set_item("facts_superseded", r.facts_superseded)?;
    out.set_item("facts_unchanged", r.facts_unchanged)?;
    out.set_item("essence_ops_applied", r.essence_ops_applied)?;
    out.set_item("essence_ops_unchanged", r.essence_ops_unchanged)?;
    out.set_item("turns_added", r.turns_added)?;
    out.set_item("turns_skipped", r.turns_skipped)?;
    out.set_item("turns_truncated", r.turns_truncated)?;
    out.set_item("turns_chunked", r.turns_chunked)?;
    out.set_item("already_applied", r.already_applied)?;
    out.set_item("dry_run", r.dry_run)?;
    out.set_item("event_id", r.event_id.clone())?;
    out.set_item("commit_message", r.commit_message.clone())?;
    out.set_item("event_digest", r.event_digest.clone())?;
    out.set_item("txn_id", r.txn_id)?;
    let outcomes = PyList::empty_bound(py);
    for fo in &r.fact_outcomes {
        let fd = PyDict::new_bound(py);
        fd.set_item("key", fo.key.clone())?;
        fd.set_item("id", fo.id.clone())?;
        fd.set_item("outcome", &fo.outcome)?;
        fd.set_item("confirmed", fo.confirmed)?;
        outcomes.append(fd)?;
    }
    out.set_item("fact_outcomes", outcomes)?;
    Ok(out.into_any().unbind())
}

fn essence_scope_from(thread: Option<String>, project: bool) -> PyResult<CoreEssenceScope> {
    match (thread, project) {
        (Some(t), false) => Ok(CoreEssenceScope::Thread(t)),
        (None, true) => Ok(CoreEssenceScope::Project),
        (None, false) => Err(PyValueError::new_err(
            "essence: pass either thread=<id> or project=True",
        )),
        (Some(_), true) => Err(PyValueError::new_err(
            "essence: `thread` and `project` are mutually exclusive",
        )),
    }
}

/// Phase 12.1: write-outcome enum → stable Python string.
/// 13a (13.5): a `visibility` argument (levels, or `all`).
fn vis_arg(v: Option<Vec<String>>) -> PyResult<mnemo_core::VisibilitySet> {
    mnemo_core::VisibilitySet::parse(&v.unwrap_or_default()).map_err(to_py)
}

/// 13a: a task as a dict.
fn task_dict(py: Python<'_>, t: &mnemo_core::Task) -> PyResult<PyObject> {
    let d = PyDict::new_bound(py);
    d.set_item("slug", &t.slug)?;
    d.set_item("title", &t.title)?;
    d.set_item("body", &t.body)?;
    d.set_item("role", t.role.clone())?;
    d.set_item("status", &t.status)?;
    d.set_item("owner", t.owner.clone())?;
    d.set_item("creator", &t.creator)?;
    d.set_item("after", t.after.clone())?;
    d.set_item("pre_approved", t.pre_approved)?;
    d.set_item("refs", t.refs.clone())?;
    d.set_item("created_at", t.created_at)?;
    let h: Vec<PyObject> = t
        .history
        .iter()
        .map(|v| json_to_py(py, v))
        .collect::<PyResult<_>>()?;
    d.set_item("history", h)?;
    Ok(d.into_any().unbind())
}

/// v0.18.0: a finding as a dict.
fn finding_dict(py: Python<'_>, f: &mnemo_core::Finding) -> PyResult<PyObject> {
    let d = PyDict::new_bound(py);
    d.set_item("id", &f.id)?;
    d.set_item("record_id", f.record_id.to_string())?;
    d.set_item("batch", &f.batch)?;
    d.set_item("category", &f.category)?;
    d.set_item("priority", &f.priority)?;
    d.set_item("title", &f.title)?;
    d.set_item("body", &f.body)?;
    d.set_item("refs", f.refs.clone())?;
    d.set_item("author", f.author.clone())?;
    d.set_item("status", &f.status)?;
    d.set_item("triage", f.triage.clone())?;
    d.set_item("triaged_by", f.triaged_by.clone())?;
    d.set_item("verified_ref", f.verified_ref.clone())?;
    d.set_item("verified_by", f.verified_by.clone())?;
    d.set_item("created_at", f.created_at)?;
    let h: Vec<PyObject> = f
        .history
        .iter()
        .map(|v| json_to_py(py, v))
        .collect::<PyResult<_>>()?;
    d.set_item("history", h)?;
    Ok(d.into_any().unbind())
}

/// 13a: a claim status as a dict.
fn claim_status(py: Python<'_>, st: mnemo_core::ClaimStatus) -> PyResult<PyObject> {
    let d = PyDict::new_bound(py);
    match st {
        mnemo_core::ClaimStatus::Held { expires_at } => {
            d.set_item("status", "held")?;
            d.set_item("expires_at", expires_at)?;
        }
        mnemo_core::ClaimStatus::Released => d.set_item("status", "released")?,
        mnemo_core::ClaimStatus::Lost => d.set_item("status", "lost")?,
    }
    Ok(d.into_any().unbind())
}

/// 13a: a message as a dict.
fn message_dict(py: Python<'_>, m: &mnemo_core::Message) -> PyResult<PyObject> {
    let d = PyDict::new_bound(py);
    d.set_item("id", m.id.to_string())?;
    d.set_item("to", &m.to)?;
    d.set_item("from", &m.from)?;
    d.set_item("subject", &m.subject)?;
    d.set_item("body", &m.body)?;
    d.set_item("refs", m.refs.clone())?;
    d.set_item("conversation", &m.conversation)?;
    d.set_item("hops", m.hops)?;
    d.set_item("status", &m.status)?;
    d.set_item("delivery", &m.delivery)?;
    d.set_item("created_at", m.created_at)?;
    d.set_item("acked_at", m.acked_at)?;
    Ok(d.into_any().unbind())
}

/// 13a: the caller keys (visibility, `review_by`, `as_of`), checked.
fn fresh_keys(
    visibility: Option<String>,
    review_by: Option<i64>,
    as_of: Option<i64>,
) -> PyResult<serde_json::Map<String, serde_json::Value>> {
    let mut m = serde_json::Map::new();
    if let Some(v) = visibility {
        m.insert(mnemo_core::MNEMO_META_VISIBILITY.into(), v.into());
    }
    if let Some(t) = review_by {
        m.insert(mnemo_core::MNEMO_META_REVIEW_BY.into(), t.into());
    }
    if let Some(t) = as_of {
        m.insert(mnemo_core::MNEMO_META_AS_OF.into(), t.into());
    }
    for (k, v) in &m {
        mnemo_core::check_caller_key(k, v).map_err(PyValueError::new_err)?;
    }
    Ok(m)
}

fn write_outcome_str(o: WriteOutcome) -> &'static str {
    match o {
        WriteOutcome::Added => "added",
        WriteOutcome::Superseded => "superseded",
        WriteOutcome::Unchanged => "unchanged",
        WriteOutcome::Updated => "updated",
    }
}

/// Parse a memory-type string, raising `ValueError` on an unknown value.
fn parse_type(s: &str) -> PyResult<MemoryType> {
    MemoryType::parse(s).ok_or_else(|| PyValueError::new_err(format!("unknown memory_type '{s}'")))
}

/// Parse a ULID string, raising `ValueError` on a malformed id.
fn parse_id(s: &str) -> PyResult<Ulid> {
    Ulid::from_string(s).map_err(|_| PyValueError::new_err(format!("invalid memory id '{s}'")))
}

/// Accept either `str` (UTF-8 encoded) or `bytes` from Python and
/// return a `Vec<u8>`. Used by `cache_put` / `cache_put_semantic` so
/// callers don't have to pre-encode text values.
fn py_value_to_bytes(v: &pyo3::Bound<'_, pyo3::PyAny>) -> PyResult<Vec<u8>> {
    if let Ok(s) = v.extract::<String>() {
        return Ok(s.into_bytes());
    }
    if let Ok(b) = v.extract::<Vec<u8>>() {
        return Ok(b);
    }
    Err(PyTypeError::new_err("cache value must be str or bytes"))
}

/// Convert a `serde_json::Value` into the equivalent Python object.
fn json_to_py(py: Python<'_>, v: &serde_json::Value) -> PyResult<PyObject> {
    use serde_json::Value;
    Ok(match v {
        Value::Null => py.None(),
        Value::Bool(b) => b.into_py(py),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.into_py(py)
            } else if let Some(u) = n.as_u64() {
                u.into_py(py)
            } else {
                n.as_f64().unwrap_or(0.0).into_py(py)
            }
        }
        Value::String(s) => s.into_py(py),
        Value::Array(a) => {
            let list = PyList::empty_bound(py);
            for item in a {
                list.append(json_to_py(py, item)?)?;
            }
            list.into_any().unbind()
        }
        Value::Object(o) => {
            let d = PyDict::new_bound(py);
            for (k, val) in o {
                d.set_item(k, json_to_py(py, val)?)?;
            }
            d.into_any().unbind()
        }
    })
}

/// Convert a Python object into a `serde_json::Value` (used for metadata).
fn py_to_json(obj: &Bound<'_, PyAny>) -> PyResult<serde_json::Value> {
    use serde_json::Value;
    if obj.is_none() {
        return Ok(Value::Null);
    }
    // bool must be checked before int — Python's bool is an int subclass.
    if let Ok(b) = obj.extract::<bool>() {
        return Ok(Value::Bool(b));
    }
    if let Ok(i) = obj.extract::<i64>() {
        return Ok(Value::from(i));
    }
    if let Ok(f) = obj.extract::<f64>() {
        return Ok(Value::from(f));
    }
    if let Ok(s) = obj.extract::<String>() {
        return Ok(Value::String(s));
    }
    if let Ok(list) = obj.downcast::<PyList>() {
        let mut arr = Vec::with_capacity(list.len());
        for item in list.iter() {
            arr.push(py_to_json(&item)?);
        }
        return Ok(Value::Array(arr));
    }
    if let Ok(dict) = obj.downcast::<PyDict>() {
        let mut map = serde_json::Map::new();
        for (k, val) in dict.iter() {
            map.insert(k.extract::<String>()?, py_to_json(&val)?);
        }
        return Ok(Value::Object(map));
    }
    Err(PyTypeError::new_err(
        "metadata values must be null, bool, int, float, str, list, or dict",
    ))
}

/// Render a [`Memory`] as a Python dict.
fn memory_to_dict(py: Python<'_>, m: &Memory) -> PyResult<PyObject> {
    let d = PyDict::new_bound(py);
    d.set_item("id", m.id.to_string())?;
    d.set_item("content", &m.content)?;
    d.set_item("memory_type", m.memory_type.as_str())?;
    d.set_item("vector", m.vector.clone())?;
    d.set_item("agent_id", &m.agent_id)?;
    d.set_item("session_id", m.session_id.clone())?;
    d.set_item(
        "scope",
        match m.scope {
            Scope::Private => "private",
            Scope::Shared => "shared",
        },
    )?;
    d.set_item("created_at", m.created_at)?;
    d.set_item("accessed_at", m.accessed_at)?;
    d.set_item("access_count", m.access_count)?;
    d.set_item("importance", m.importance)?;
    d.set_item("ttl_secs", m.ttl_secs)?;
    let meta = PyDict::new_bound(py);
    for (k, v) in &m.metadata {
        meta.set_item(k, json_to_py(py, v)?)?;
    }
    d.set_item("metadata", meta)?;
    Ok(d.into_any().unbind())
}

/// Apply v0.26.0/v0.27.0 provenance metadata (`refs`, `epistemic`, `confirm`,
/// `confirmed_by`) onto a `Memory` before writing (`RB-027.1`).
///
/// Rejects conflicting `epistemic="hypothesis"` + `confirm=True`, pre-stamps
/// `_mnemo.epistemic = "fact"` when `confirm=True` so repeated keyed writes
/// hit `WriteOutcome::Unchanged`, and returns optional `ConfirmOpts`.
fn apply_provenance_opts(
    memory: &mut Memory,
    refs: Option<Vec<String>>,
    epistemic: Option<String>,
    confirm: bool,
    confirmed_by: Option<String>,
) -> PyResult<Option<mnemo_core::ConfirmOpts>> {
    if let Some(ref_list) = refs {
        let cleaned: Vec<serde_json::Value> = ref_list
            .into_iter()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .map(serde_json::Value::String)
            .collect();
        if !cleaned.is_empty() {
            memory.metadata.insert(
                mnemo_core::MNEMO_META_REFS.into(),
                serde_json::Value::Array(cleaned),
            );
        }
    }
    if let Some(ep) = epistemic {
        let normalized = ep.trim().to_ascii_lowercase();
        if !mnemo_core::EPISTEMIC_VALUES.contains(&normalized.as_str()) {
            return Err(exc::InvalidArgumentError::new_err(format!(
                "invalid epistemic value '{ep}' (expected one of {})",
                mnemo_core::EPISTEMIC_VALUES.join(", ")
            )));
        }
        if confirm && normalized == "hypothesis" {
            return Err(exc::InvalidArgumentError::new_err(
                "cannot pass both epistemic='hypothesis' and confirm=True",
            ));
        }
        memory.metadata.insert(
            mnemo_core::MNEMO_META_EPISTEMIC.into(),
            serde_json::Value::String(normalized),
        );
    } else if confirm {
        memory.metadata.insert(
            mnemo_core::MNEMO_META_EPISTEMIC.into(),
            serde_json::Value::String("fact".into()),
        );
    }
    if confirm {
        let mut co = mnemo_core::ConfirmOpts::via("cli");
        if let Some(by) = confirmed_by {
            co = co.by(by);
        }
        Ok(Some(co))
    } else {
        Ok(None)
    }
}

/// Apply v0.28.0 pinned invariant metadata (`pinned`, `pin_scope`) onto a `Memory`.
fn apply_pin_opts(memory: &mut Memory, pinned: bool, pin_scope: Option<String>) -> PyResult<()> {
    let scope = match pin_scope {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                return Err(exc::InvalidArgumentError::new_err(
                    "pin_scope must not be empty",
                ));
            }
            Some(trimmed)
        }
        None => None,
    };
    if pinned || scope.is_some() {
        memory.metadata.insert(
            mnemo_core::MNEMO_META_PINNED.into(),
            serde_json::Value::Bool(true),
        );
        if let Some(s) = scope {
            memory.metadata.insert(
                mnemo_core::MNEMO_META_PIN_SCOPE.into(),
                serde_json::Value::String(s),
            );
        }
    }
    Ok(())
}

/// Build `_mnemo.pinned` / `_mnemo.pin_scope` caller keys for `update`/`update_text` (`RB-028.4`).
fn pin_update_keys(
    pinned: Option<bool>,
    pin_scope: Option<String>,
) -> PyResult<serde_json::Map<String, serde_json::Value>> {
    let mut out = serde_json::Map::new();
    match (pinned, pin_scope) {
        (Some(false), Some(ref s)) if !s.trim().is_empty() => {
            return Err(exc::InvalidArgumentError::new_err(
                "update: cannot pass both pinned=False and non-empty pin_scope",
            ));
        }
        (Some(false), _) => {
            out.insert(
                mnemo_core::MNEMO_META_PINNED.into(),
                serde_json::Value::Null,
            );
            out.insert(
                mnemo_core::MNEMO_META_PIN_SCOPE.into(),
                serde_json::Value::Null,
            );
        }
        (pinned_opt, Some(raw)) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                out.insert(
                    mnemo_core::MNEMO_META_PIN_SCOPE.into(),
                    serde_json::Value::Null,
                );
                if pinned_opt == Some(true) {
                    out.insert(
                        mnemo_core::MNEMO_META_PINNED.into(),
                        serde_json::Value::Bool(true),
                    );
                }
            } else {
                mnemo_core::check_caller_key(
                    mnemo_core::MNEMO_META_PIN_SCOPE,
                    &serde_json::Value::String(trimmed.clone()),
                )
                .map_err(exc::InvalidArgumentError::new_err)?;
                out.insert(
                    mnemo_core::MNEMO_META_PINNED.into(),
                    serde_json::Value::Bool(true),
                );
                out.insert(
                    mnemo_core::MNEMO_META_PIN_SCOPE.into(),
                    serde_json::Value::String(trimmed),
                );
            }
        }
        (Some(true), None) => {
            out.insert(
                mnemo_core::MNEMO_META_PINNED.into(),
                serde_json::Value::Bool(true),
            );
        }
        (None, None) => {}
    }
    Ok(out)
}

/// Confirm a keyed upsert inside the same write lock, preserving
/// `WriteOutcome::Unchanged` and historical `_mnemo.confirmed_at` when an
/// identical write targets an already-confirmed record (`RB-027.1`).
fn confirm_keyed_if_needed(
    db: &mut Core,
    id: &Ulid,
    outcome: WriteOutcome,
    co: mnemo_core::ConfirmOpts,
) -> mnemo_core::Result<()> {
    if outcome == WriteOutcome::Unchanged && co.refs.is_empty() {
        if let Ok(live) = db.get(id) {
            if live
                .metadata
                .contains_key(mnemo_core::MNEMO_META_CONFIRMED_AT)
            {
                return Ok(());
            }
        }
    }
    db.confirm_memory(&id.to_string(), co)?;
    Ok(())
}

/// Full secret & OS home-path redaction for a [`mnemo_core::WhyEntry`] (`RB-027.4`),
/// matching Node's `sanitize_why_entry`.
fn sanitize_why_entry(e: &mut mnemo_core::WhyEntry) {
    let san = mnemo_core::redact::sanitize_for_share;
    e.content = san(&e.content);
    e.badge = san(&e.badge);
    if let Some(ref mut k) = e.key {
        *k = san(k);
    }
    for r in &mut e.refs {
        *r = san(r);
    }
    for l in &mut e.links {
        *l = san(l);
    }
    if let Some(ref mut eid) = e.event_id {
        *eid = san(eid);
    }
    if let Some(ref mut msg) = e.commit_message {
        *msg = san(msg);
    }
    for ck in &mut e.coupled_keys {
        *ck = san(ck);
    }
    match &mut e.epistemic {
        mnemo_core::EpistemicState::Fact {
            sources,
            confirmed_by,
            ..
        } => {
            for s in sources.iter_mut() {
                *s = san(s);
            }
            if let Some(actor) = confirmed_by {
                *actor = san(actor);
            }
        }
        mnemo_core::EpistemicState::Stale { reasons } => {
            for r in reasons.iter_mut() {
                *r = san(r);
            }
        }
        _ => {}
    }
}

/// Full secret & OS home-path redaction for a [`mnemo_core::WhyReport`] (`RB-027.4`),
/// covering target, all 4 entry buckets (including `Fact` sources & `confirmed_by`,
/// `Stale` reasons), `related_tasks` (including auto-generated `slug`), `related_findings`,
/// `open_questions`, and `degraded`.
fn sanitize_why_report(report: &mut mnemo_core::WhyReport) {
    let san = mnemo_core::redact::sanitize_for_share;
    report.target = san(&report.target);
    for e in &mut report.facts {
        sanitize_why_entry(e);
    }
    for e in &mut report.unconfirmed {
        sanitize_why_entry(e);
    }
    for e in &mut report.hypotheses {
        sanitize_why_entry(e);
    }
    for e in &mut report.history {
        sanitize_why_entry(e);
    }
    for t in &mut report.related_tasks {
        t.slug = san(&t.slug);
        t.title = san(&t.title);
        for r in &mut t.refs {
            *r = san(r);
        }
    }
    for f in &mut report.related_findings {
        f.id = san(&f.id);
        f.title = san(&f.title);
        for r in &mut f.refs {
            *r = san(r);
        }
    }
    for q in &mut report.open_questions {
        q.content = san(&q.content);
    }
    for d in &mut report.degraded {
        *d = san(d);
    }
}

fn why_report_to_py(
    py: Python<'_>,
    mut report: mnemo_core::WhyReport,
    budget_bytes: usize,
) -> PyResult<PyObject> {
    sanitize_why_report(&mut report);
    let (rendered, trunc) = report.render_text(budget_bytes);
    report.truncated = report.truncated || trunc;
    let mut val = serde_json::to_value(&report)
        .map_err(|e| PyRuntimeError::new_err(format!("serialize WhyReport: {e}")))?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("rendered".into(), serde_json::Value::String(rendered));
    }
    json_to_py(py, &val)
}

/// v0.15 (12.3 step 5b): `supersedes=` needs `key=`, and is a memory id.
fn parse_supersedes(key: &Option<String>, supersedes: Option<String>) -> PyResult<Option<Ulid>> {
    match (key, supersedes) {
        (_, None) => Ok(None),
        (None, Some(_)) => Err(pyo3::exceptions::PyValueError::new_err(
            "supersedes= needs key=: it puts a memory written without a key under one",
        )),
        (Some(_), Some(id)) => Ulid::from_string(&id).map(Some).map_err(|e| {
            pyo3::exceptions::PyValueError::new_err(format!("supersedes: not a memory id: {e}"))
        }),
    }
}

// --- Embedder bridge (Phase 3 PR 10a) -----------------------------------

/// Wraps a Python callable `fn(texts: list[str]) -> list[list[float]]`
/// so the Rust core can treat it as any other `Embedder`. The identity
/// is captured once at registration (so the Rust-side manifest-check
/// path doesn't re-enter Python unnecessarily) and the callable is
/// invoked under the GIL on each `embed`.
///
/// Error-path convention: a Python exception raised inside the
/// callback is converted into `MnemoError::Invalid` with the Python
/// error string — the engine then surfaces that as a `RuntimeError`
/// to the next Python frame via `to_py`.
struct PyFnEmbedder {
    identity: EmbedderIdentity,
    callback: Py<PyAny>,
    /// 12.3 step 4: the query-side callable, when queries are embedded
    /// differently (`set_embedder(query_fn=…)`).
    query_callback: Option<Py<PyAny>>,
}

/// Call a Python embedder callable with a list of strs.
fn call_py_embedder(callback: &Py<PyAny>, texts: &[&str]) -> mnemo_core::Result<Vec<Vec<f32>>> {
    Python::with_gil(|py| {
        // Pass a Python list of strs; keeps the common
        // `sentence-transformers` / OpenAI shape natural.
        let arg = pyo3::types::PyList::new_bound(py, texts);
        let out = callback.call1(py, (arg,)).map_err(|e| {
            mnemo_core::MnemoError::Invalid(format!("embedder callback raised: {e}"))
        })?;
        let vecs: Vec<Vec<f32>> = out.extract(py).map_err(|e| {
            mnemo_core::MnemoError::Invalid(format!(
                "embedder must return list[list[float]]; got {e}"
            ))
        })?;
        Ok(vecs)
    })
}

impl Embedder for PyFnEmbedder {
    fn identity(&self) -> EmbedderIdentity {
        self.identity.clone()
    }

    fn embed(&self, texts: &[&str]) -> mnemo_core::Result<Vec<Vec<f32>>> {
        call_py_embedder(&self.callback, texts)
    }

    fn embed_query(&self, texts: &[&str]) -> mnemo_core::Result<Vec<Vec<f32>>> {
        call_py_embedder(
            self.query_callback.as_ref().unwrap_or(&self.callback),
            texts,
        )
    }
}

// --- shared mode's cancel token -------------------------------------------

/// Cancels a shared-mode handle's call that is waiting for the file's lock,
/// from another thread. The call raises `CancelledError` and changes
/// nothing. A cancel reaches only a call that is waiting; once a call holds
/// the lock it runs to its end. A cancelled token stays cancelled: give
/// the handle a new one with `set_cancel` for its later calls.
#[pyclass]
#[derive(Clone)]
struct CancelToken {
    inner: mnemo_core::CancelToken,
}

#[pymethods]
impl CancelToken {
    #[new]
    fn new() -> Self {
        CancelToken {
            inner: mnemo_core::CancelToken::new(),
        }
    }

    /// Cancel every waiting call that holds this token, now and later.
    fn cancel(&self) {
        self.inner.cancel()
    }

    /// Whether `cancel()` has been called.
    #[getter]
    fn cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }
}

// --- the Mnemo class -----------------------------------------------------

/// An open, encrypted Mnemo database.
#[pyclass]
struct Mnemo {
    /// The Rust core. Wrapped in `Option` so `close()` can `take()` and
    /// drop it — dropping releases the OS advisory file lock. Pre-PY-1
    /// this was a plain `Core`, which meant `close()` only flushed and
    /// the lock stayed held until Python's GC collected the object.
    /// A quick `db.close(); reopen(path)` in the same process raised
    /// `Locked`; only `del db` released the lock. PY-1 fixes that.
    inner: Option<Handle>,
    path: String,
    /// Mirror of the current cache flush policy so `cache_put` and
    /// friends know whether to force an eager `flush()` (the historic
    /// Python behavior under `Strict`) or defer to the engine's
    /// batched auto-flush. Set by `set_cache_flush_policy`; defaults
    /// to `false` (i.e. `Strict`, eager flush) so existing callers
    /// see unchanged semantics.
    batched_cache_flush: bool,
}

/// The engine handle behind a Python `Mnemo`: a plain read-write (or
/// read-only) handle, or a shared-mode one (12.4, `shared=True`).
// Both variants are a few KB and close in size; there's one per Python
// object, so boxing either buys nothing.
#[allow(clippy::large_enum_variant)]
enum Handle {
    Plain(Core),
    Shared(SharedMnemo),
}

impl Handle {
    /// Run `f` as one read: directly on a plain handle, or in one shared
    /// read window (the shared lock, after catching up). A shared window
    /// can wait up to its deadline for the lock, so it releases the GIL.
    fn read<R: Send>(
        &mut self,
        f: impl FnOnce(&mut Core) -> mnemo_core::Result<R> + Send,
    ) -> mnemo_core::Result<R> {
        match self {
            Handle::Plain(c) => f(c),
            Handle::Shared(s) => Python::with_gil(|py| py.allow_threads(|| s.read(f))),
        }
    }

    /// Run `f` as one write: directly on a plain handle, or in one shared
    /// write window, which commits before it returns (GIL released).
    fn write<R: Send>(
        &mut self,
        f: impl FnOnce(&mut Core) -> mnemo_core::Result<R> + Send,
    ) -> mnemo_core::Result<R> {
        match self {
            Handle::Plain(c) => f(c),
            Handle::Shared(s) => Python::with_gil(|py| py.allow_threads(|| s.write(f))),
        }
    }

    fn embedder_arc(&self) -> Option<std::sync::Arc<dyn Embedder>> {
        match self {
            Handle::Plain(c) => c.embedder_arc(),
            Handle::Shared(s) => s.embedder_arc(),
        }
    }
}

impl Mnemo {
    /// The engine handle, raising a Python `RuntimeError: database is
    /// closed` if `close()` or `__exit__` has already released it. PY-1:
    /// every public method routes through here, so a post-close call gives
    /// a clear error instead of a panic or "already borrowed".
    fn handle(&mut self) -> PyResult<&mut Handle> {
        self.inner
            .as_mut()
            .ok_or_else(|| PyRuntimeError::new_err("database is closed"))
    }

    fn handle_ref(&self) -> PyResult<&Handle> {
        self.inner
            .as_ref()
            .ok_or_else(|| PyRuntimeError::new_err("database is closed"))
    }

    fn is_shared(&self) -> bool {
        matches!(self.inner, Some(Handle::Shared(_)))
    }

    /// One read (12.4: one engine call per window, so every Python method
    /// is one `rd` or one `wr`).
    fn rd<R: Send>(
        &mut self,
        f: impl FnOnce(&mut Core) -> mnemo_core::Result<R> + Send,
    ) -> PyResult<R> {
        self.handle()?.read(f).map_err(to_py)
    }

    /// One write.
    fn wr<R: Send>(
        &mut self,
        f: impl FnOnce(&mut Core) -> mnemo_core::Result<R> + Send,
    ) -> PyResult<R> {
        self.handle()?.write(f).map_err(to_py)
    }

    /// [`Mnemo::rd`] with the GIL released (PY-1), for the heavy reads.
    fn rd_nogil<R: Send>(
        &mut self,
        py: Python<'_>,
        f: impl FnOnce(&mut Core) -> mnemo_core::Result<R> + Send,
    ) -> PyResult<R> {
        let h = self.handle()?;
        py.allow_threads(|| h.read(f)).map_err(to_py)
    }

    /// [`Mnemo::wr`] with the GIL released.
    fn wr_nogil<R: Send>(
        &mut self,
        py: Python<'_>,
        f: impl FnOnce(&mut Core) -> mnemo_core::Result<R> + Send,
    ) -> PyResult<R> {
        let h = self.handle()?;
        py.allow_threads(|| h.write(f)).map_err(to_py)
    }

    /// The registered embedder, or the Python error for none.
    fn embedder(&self) -> PyResult<std::sync::Arc<dyn Embedder>> {
        self.handle_ref()?
            .embedder_arc()
            .ok_or_else(|| PyRuntimeError::new_err("no embedder registered on this handle"))
    }

    /// Flush the store unless the caller opted into the batched
    /// cache-flush lane (see `set_cache_flush_policy`). Called by
    /// every cache mutation (`cache_put`, `cache_delete`,
    /// `cache_purge`, `cache_put_semantic`) so those methods retain
    /// their historic "durable on return" semantics under the default
    /// `Strict` policy but let the engine's own auto-flush decide
    /// under `Batched`.
    fn maybe_flush_after_cache_write(&mut self) -> PyResult<()> {
        if self.batched_cache_flush {
            // Engine's `should_auto_flush` already fired inside the
            // preceding cache call if the batched thresholds tripped;
            // nothing to do here.
            Ok(())
        } else if self.is_shared() {
            // Each shared write window has committed already.
            Ok(())
        } else {
            self.wr(|db| db.flush())
        }
    }
}

#[pymethods]
impl Mnemo {
    /// Store a memory; returns its ULID as a string.
    ///
    /// Phase 12.1: when `key` is set the write takes the keyed-upsert
    /// path (`remember_keyed`) and returns a `{"id": str, "outcome":
    /// str}` dict instead of a bare ULID string. `outcome` is one of
    /// `"added"`, `"superseded"`, `"unchanged"`. Without `key` the
    /// return value is still just the ULID string for backward
    /// compatibility.
    ///
    /// `supersedes` (v0.15, with `key` only): the id of an existing memory
    /// written without a key, which this write adopts as the key's first
    /// version and supersedes (it stops showing in recall but stays in
    /// `history(key)`). If the new content matches it, no new record is
    /// written: it takes the key, and the outcome is `"updated"`.
    #[pyo3(signature = (content, memory_type, vector, *, agent_id=None,
                        importance=None, session_id=None, ttl_secs=None,
                        shared=false, metadata=None, key=None, supersedes=None,
                        visibility=None, review_by=None, as_of=None,
                        refs=None, epistemic=None, confirm=false, confirmed_by=None,
                        pinned=false, pin_scope=None))]
    #[allow(clippy::too_many_arguments)]
    fn remember(
        &mut self,
        py: Python<'_>,
        content: String,
        memory_type: &str,
        vector: Vec<f32>,
        agent_id: Option<String>,
        importance: Option<f32>,
        session_id: Option<String>,
        ttl_secs: Option<i64>,
        shared: bool,
        metadata: Option<Bound<'_, PyDict>>,
        key: Option<String>,
        supersedes: Option<String>,
        visibility: Option<String>,
        review_by: Option<i64>,
        as_of: Option<i64>,
        refs: Option<Vec<String>>,
        epistemic: Option<String>,
        confirm: bool,
        confirmed_by: Option<String>,
        pinned: bool,
        pin_scope: Option<String>,
    ) -> PyResult<PyObject> {
        let fresh = fresh_keys(visibility, review_by, as_of)?;
        let mut memory = Memory::new(content, parse_type(memory_type)?, vector);
        memory.metadata.extend(fresh);
        if let Some(a) = agent_id {
            memory = memory.with_agent(a);
        }
        if let Some(i) = importance {
            memory = memory.with_importance(i);
        }
        if let Some(s) = session_id {
            memory = memory.with_session(s);
        }
        if let Some(t) = ttl_secs {
            memory = memory.with_ttl(t);
        }
        if shared {
            memory = memory.with_scope(Scope::Shared);
        }
        if let Some(dict) = metadata {
            for (k, v) in dict.iter() {
                memory
                    .metadata
                    .insert(k.extract::<String>()?, py_to_json(&v)?);
            }
        }
        let confirm_opts =
            apply_provenance_opts(&mut memory, refs, epistemic, confirm, confirmed_by)?;
        apply_pin_opts(&mut memory, pinned, pin_scope)?;
        let supersedes = parse_supersedes(&key, supersedes)?;
        match key {
            None => {
                let id = self.wr(|db| {
                    let id = db.remember(memory)?;
                    if let Some(co) = confirm_opts {
                        db.confirm_memory(&id.to_string(), co)?;
                    }
                    Ok(id)
                })?;
                Ok(id.to_string().into_py(py))
            }
            Some(k) => {
                let (id, outcome) = self.wr(|db| {
                    let (id, outcome) = match &supersedes {
                        Some(old) => db.remember_keyed_superseding(memory, &k, old)?,
                        None => db.remember_keyed(memory, &k)?,
                    };
                    if let Some(co) = confirm_opts {
                        confirm_keyed_if_needed(db, &id, outcome, co)?;
                    }
                    Ok((id, outcome))
                })?;
                let out = PyDict::new_bound(py);
                out.set_item("id", id.to_string())?;
                out.set_item("outcome", write_outcome_str(outcome))?;
                Ok(out.into_any().unbind())
            }
        }
    }

    /// Register a text embedder for this handle (Phase 3 PR 10a).
    ///
    /// `fn_` is any Python callable with the shape
    /// `embed(texts: list[str]) -> list[list[float]]`. `name`,
    /// `dimensions`, and `normalize` describe the embedder's identity;
    /// the file records them on the first registration (every file, and
    /// the scaffold manifest too when there is one) and checks them on
    /// every later one, so a subsequent open catches an embedder swap.
    ///
    /// `query_fn` and `query_convention` (12.3 step 4, v0.15): for a model
    /// that embeds queries differently from documents. `query_fn` has
    /// `fn_`'s shape and embeds the query of every `recall_text`;
    /// `query_convention` names the difference (`"bge-query-instruction"`,
    /// say) and is part of the identity, so a file embedded one way refuses
    /// an embedder that queries another way. Pass both or neither
    /// (`ValueError` otherwise). Without them, queries go through `fn_` as
    /// before.
    ///
    /// Raises `RuntimeError` on dimension mismatch
    /// (`dimensions != db.dimensions()`) or on an identity mismatch
    /// with the identity the file records.
    #[pyo3(signature = (fn_, *, name, dimensions, normalize=true, query_fn=None,
                        query_convention=None))]
    fn set_embedder(
        &mut self,
        fn_: Py<PyAny>,
        name: String,
        dimensions: usize,
        normalize: bool,
        query_fn: Option<Py<PyAny>>,
        query_convention: Option<String>,
    ) -> PyResult<()> {
        let query_convention = match (&query_fn, query_convention) {
            (Some(_), Some(c)) if !c.is_empty() => c,
            (None, None) => String::new(),
            (None, Some(c)) if c.is_empty() => String::new(),
            _ => {
                return Err(pyo3::exceptions::PyValueError::new_err(
                    "pass query_fn and query_convention together (a non-empty \
                     convention names how query_fn differs from fn_), or neither",
                ))
            }
        };
        let identity = EmbedderIdentity {
            name,
            dimensions,
            normalize,
            query_convention,
        };
        let embedder = PyFnEmbedder {
            identity,
            callback: fn_,
            query_callback: query_fn,
        };
        match self.handle()? {
            Handle::Plain(c) => c.set_embedder(embedder).map_err(to_py),
            // A read window when the file already records this embedder.
            Handle::Shared(s) => s.set_embedder(embedder).map_err(to_py),
        }
    }

    /// 12.3 step 5 (v0.15): register the built-in embedder
    /// (snowflake-arctic-embed-xs on candle, 384 dimensions) on this handle,
    /// in place of `set_embedder`. Its model is loaded from the cache
    /// directory, and fetched there first (91.0 MB, said on stderr) if it
    /// isn't in it yet; see `install_builtin_embedder`. `model_dir` loads
    /// the three files from a directory of your own instead, and never
    /// downloads.
    ///
    /// With the built-in, `recall_text` is identifier-aware: the question's
    /// plain words aren't scored as keywords, and the identifiers in it
    /// (`snapshot_list`, `--features`, `store.rs`, ...) are, unless you pass
    /// `keywords`.
    ///
    /// Raises `RuntimeError` when the model can't be fetched or loaded (no
    /// network, say), `EmbedderMismatchError` when the file records another
    /// embedder, `DimensionMismatchError` on a file that isn't 384-wide, and
    /// `RuntimeError` in a build without the built-in embedder.
    #[pyo3(signature = (*, model_dir=None))]
    fn use_builtin_embedder(&mut self, py: Python<'_>, model_dir: Option<String>) -> PyResult<()> {
        #[cfg(feature = "embed-candle")]
        {
            let embedder = py
                .allow_threads(move || match model_dir {
                    Some(d) => mnemo_core::BuiltinEmbedder::from_dir(std::path::Path::new(&d)),
                    None => mnemo_core::BuiltinEmbedder::load_or_install(&mut |m| eprintln!("{m}")),
                })
                .map_err(to_py)?;
            match self.handle()? {
                Handle::Plain(c) => c.set_embedder(embedder).map_err(to_py),
                Handle::Shared(s) => s.set_embedder(embedder).map_err(to_py),
            }
        }
        #[cfg(not(feature = "embed-candle"))]
        {
            let _ = (py, model_dir);
            Err(PyRuntimeError::new_err(
                "this build of mnemo_engine has no built-in embedder (use set_embedder)",
            ))
        }
    }

    /// Embed `content` with the registered embedder and `remember` the
    /// result. Accepts the same per-memory kwargs as `remember` so
    /// callers can migrate code wholesale: swap `remember(content,
    /// type, vector, …)` for `remember_text(content, type, …)` and
    /// drop the explicit vector.
    ///
    /// Raises `RuntimeError` if no embedder is registered (call
    /// `set_embedder` first), if the embedder returned the wrong
    /// vector width, or if the callback raised a Python exception.
    #[pyo3(signature = (content, memory_type, *, agent_id=None,
                        importance=None, session_id=None, ttl_secs=None,
                        shared=false, metadata=None, key=None, supersedes=None,
                        visibility=None, review_by=None, as_of=None,
                        refs=None, epistemic=None, confirm=false, confirmed_by=None,
                        pinned=false, pin_scope=None))]
    #[allow(clippy::too_many_arguments)]
    fn remember_text(
        slf: Py<Self>,
        py: Python<'_>,
        content: String,
        memory_type: &str,
        agent_id: Option<String>,
        importance: Option<f32>,
        session_id: Option<String>,
        ttl_secs: Option<i64>,
        shared: bool,
        metadata: Option<Bound<'_, PyDict>>,
        key: Option<String>,
        supersedes: Option<String>,
        visibility: Option<String>,
        review_by: Option<i64>,
        as_of: Option<i64>,
        refs: Option<Vec<String>>,
        epistemic: Option<String>,
        confirm: bool,
        confirmed_by: Option<String>,
        pinned: bool,
        pin_scope: Option<String>,
    ) -> PyResult<PyObject> {
        let mt = parse_type(memory_type)?;
        let fresh = fresh_keys(visibility, review_by, as_of)?;
        // PY-1 (R-001.11): take `slf: Py<Self>` instead of `&mut self` so
        // the PyO3-level `PyRefMut` does NOT live across the embedder
        // callback. We open a short `PyRef` to clone the embedder Arc,
        // drop it, invoke `embed()` with no borrow held, then open a
        // fresh `PyRefMut` to insert the memory. A Python embedder that
        // re-enters `db` (e.g. calls `db.dimensions()` for shape
        // probing or `db.cache_get(key)` for a dedupe check) now sees
        // a borrow-free Python object and succeeds; pre-PY-1 the
        // `&mut self` receiver kept the Python-level mutable borrow
        // alive for the whole call, and the re-entrant call raised
        // "Already mutably borrowed".
        // RB-028.1: enforce active policy.privacy text rules BEFORE calling the
        // Python embedder so raw PII/secrets never leave the process and
        // redacted vectors match redacted content.
        let (embedder, content) = {
            let mut s = slf.borrow_mut(py);
            let emb = s.embedder()?;
            let clean = s.rd(|db| db.enforce_text_for_write(&content, None))?;
            (emb, clean)
        }; // PyRefMut drops here before calling Python embedder
        let vector = {
            let mut vs = embedder.embed(&[content.as_str()]).map_err(to_py)?;
            vs.pop().ok_or_else(|| {
                PyRuntimeError::new_err("embedder returned no vector for the input text")
            })?
        };
        let mut memory = Memory::new(content, mt, vector);
        memory.metadata.extend(fresh);
        if let Some(a) = agent_id {
            memory = memory.with_agent(a);
        }
        if let Some(i) = importance {
            memory = memory.with_importance(i);
        }
        if let Some(s) = session_id {
            memory = memory.with_session(s);
        }
        if let Some(t) = ttl_secs {
            memory = memory.with_ttl(t);
        }
        if shared {
            memory = memory.with_scope(Scope::Shared);
        }
        if let Some(dict) = metadata {
            for (k, v) in dict.iter() {
                memory
                    .metadata
                    .insert(k.extract::<String>()?, py_to_json(&v)?);
            }
        }
        let confirm_opts =
            apply_provenance_opts(&mut memory, refs, epistemic, confirm, confirmed_by)?;
        apply_pin_opts(&mut memory, pinned, pin_scope)?;
        let supersedes = parse_supersedes(&key, supersedes)?;
        let mut s = slf.borrow_mut(py);
        match key {
            None => {
                let id = s.wr(|db| {
                    let id = db.remember(memory)?;
                    if let Some(co) = confirm_opts {
                        db.confirm_memory(&id.to_string(), co)?;
                    }
                    Ok(id)
                })?;
                Ok(id.to_string().into_py(py))
            }
            Some(k) => {
                let (id, outcome) = s.wr(|db| {
                    let (id, outcome) = match &supersedes {
                        Some(old) => db.remember_keyed_superseding(memory, &k, old)?,
                        None => db.remember_keyed(memory, &k)?,
                    };
                    if let Some(co) = confirm_opts {
                        confirm_keyed_if_needed(db, &id, outcome, co)?;
                    }
                    Ok((id, outcome))
                })?;
                let out = PyDict::new_bound(py);
                out.set_item("id", id.to_string())?;
                out.set_item("outcome", write_outcome_str(outcome))?;
                Ok(out.into_any().unbind())
            }
        }
    }

    /// Phase 12.1: edit a memory in place, preserving its ULID,
    /// `created_at` and access stats. Returns a dict
    /// `{"outcome": "updated"|"unchanged"}`. A patch whose fields all
    /// equal the live record is a no-op.
    ///
    /// A `content` change requires a matching `vector` (or use
    /// `update_text` to re-embed through the registered embedder).
    /// `metadata` fully replaces the user-visible metadata; reserved
    /// `_mnemo.*` keys on the record are preserved.
    ///
    /// `ttl_secs`:
    /// * `None` → leave the TTL unchanged,
    /// * an integer → set the TTL to that many seconds,
    /// * pass `clear_ttl=True` to drop any TTL.
    #[pyo3(signature = (id, *, content=None, vector=None, importance=None,
                        metadata=None, memory_type=None, ttl_secs=None, clear_ttl=false,
                        visibility=None, review_by=None, as_of=None,
                        pinned=None, pin_scope=None))]
    #[allow(clippy::too_many_arguments)]
    fn update(
        &mut self,
        py: Python<'_>,
        id: &str,
        content: Option<String>,
        vector: Option<Vec<f32>>,
        importance: Option<f32>,
        metadata: Option<Bound<'_, PyDict>>,
        memory_type: Option<&str>,
        ttl_secs: Option<i64>,
        clear_ttl: bool,
        visibility: Option<String>,
        review_by: Option<i64>,
        as_of: Option<i64>,
        pinned: Option<bool>,
        pin_scope: Option<String>,
    ) -> PyResult<PyObject> {
        let ulid = Ulid::from_string(id)
            .map_err(|_| PyValueError::new_err(format!("invalid ULID '{id}'")))?;
        let mut fresh = fresh_keys(visibility, review_by, as_of)?;
        fresh.extend(pin_update_keys(pinned, pin_scope)?);
        let mut patch = MemoryPatch {
            content,
            vector,
            importance,
            memory_type: memory_type.map(parse_type).transpose()?,
            caller_keys: (!fresh.is_empty()).then_some(fresh),
            ..Default::default()
        };
        if let Some(dict) = metadata {
            let mut map = serde_json::Map::new();
            for (k, v) in dict.iter() {
                map.insert(k.extract::<String>()?, py_to_json(&v)?);
            }
            patch.metadata = Some(map);
        }
        if clear_ttl {
            patch.ttl_secs = Some(None);
        } else if let Some(t) = ttl_secs {
            patch.ttl_secs = Some(Some(t));
        }
        let outcome = self.wr(|db| db.update(&ulid, patch))?;
        let out = PyDict::new_bound(py);
        out.set_item("id", id.to_string())?;
        out.set_item("outcome", write_outcome_str(outcome))?;
        Ok(out.into_any().unbind())
    }

    /// Phase 12.1: in-place update that re-embeds `new_text` through
    /// the registered embedder. Shorthand for `update(id,
    /// content=new_text, vector=embedder.embed([new_text])[0], ...)`.
    /// Other kwargs behave as in [`Mnemo::update`].
    #[pyo3(signature = (id, new_text, *, importance=None, metadata=None,
                        memory_type=None, ttl_secs=None, clear_ttl=false,
                        visibility=None, review_by=None, as_of=None,
                        pinned=None, pin_scope=None))]
    #[allow(clippy::too_many_arguments)]
    fn update_text(
        slf: Py<Self>,
        py: Python<'_>,
        id: &str,
        new_text: String,
        importance: Option<f32>,
        metadata: Option<Bound<'_, PyDict>>,
        memory_type: Option<&str>,
        ttl_secs: Option<i64>,
        clear_ttl: bool,
        visibility: Option<String>,
        review_by: Option<i64>,
        as_of: Option<i64>,
        pinned: Option<bool>,
        pin_scope: Option<String>,
    ) -> PyResult<PyObject> {
        let ulid = Ulid::from_string(id)
            .map_err(|_| PyValueError::new_err(format!("invalid ULID '{id}'")))?;
        let mut fresh = fresh_keys(visibility, review_by, as_of)?;
        fresh.extend(pin_update_keys(pinned, pin_scope)?);
        // PY-1 (R-001.11) + RB-028.1: enforce policy text rules & clone
        // embedder Arc under a short borrow, drop borrow, then embed.
        let (embedder, new_text) = {
            let mut s = slf.borrow_mut(py);
            let emb = s.embedder()?;
            let clean = s.rd(|db| db.enforce_text_for_write(&new_text, None))?;
            (emb, clean)
        };
        let vector = {
            let mut vs = embedder.embed(&[new_text.as_str()]).map_err(to_py)?;
            vs.pop().ok_or_else(|| {
                PyRuntimeError::new_err("embedder returned no vector for the input text")
            })?
        };
        let mut patch = MemoryPatch {
            content: Some(new_text),
            vector: Some(vector),
            importance,
            memory_type: memory_type.map(parse_type).transpose()?,
            caller_keys: (!fresh.is_empty()).then_some(fresh),
            ..Default::default()
        };
        if let Some(dict) = metadata {
            let mut map = serde_json::Map::new();
            for (k, v) in dict.iter() {
                map.insert(k.extract::<String>()?, py_to_json(&v)?);
            }
            patch.metadata = Some(map);
        }
        if clear_ttl {
            patch.ttl_secs = Some(None);
        } else if let Some(t) = ttl_secs {
            patch.ttl_secs = Some(Some(t));
        }
        let mut s = slf.borrow_mut(py);
        let outcome = s.wr(|db| db.update(&ulid, patch))?;
        let out = PyDict::new_bound(py);
        out.set_item("id", id.to_string())?;
        out.set_item("outcome", write_outcome_str(outcome))?;
        Ok(out.into_any().unbind())
    }

    /// Phase 12.1: walk the full chain for a keyed slot, newest first.
    /// Entry 0 is the live record (or an empty list if the slot is
    /// empty); subsequent entries are the superseded history.
    ///
    /// Slot resolution (v0.8.1 bugfix): matches keyed `remember` with
    /// the same arguments.
    ///
    /// * `agent_id=None, shared=False` → default agent's private slot
    ///   (same slot `remember(key=K)` writes to when `agent_id` is
    ///   omitted).
    /// * `agent_id="alice"` → alice's private slot.
    /// * `shared=True` → shared slot. Mutually exclusive with
    ///   `agent_id`.
    #[pyo3(signature = (key, *, agent_id=None, shared=false))]
    fn history(
        &mut self,
        py: Python<'_>,
        key: &str,
        agent_id: Option<String>,
        shared: bool,
    ) -> PyResult<PyObject> {
        use mnemo_core::KeyScope;
        if shared && agent_id.is_some() {
            return Err(PyValueError::new_err(
                "history: 'agent_id' and 'shared' are mutually exclusive",
            ));
        }
        let scope = if shared {
            KeyScope::Shared
        } else {
            match agent_id {
                Some(a) => KeyScope::Private(a),
                None => KeyScope::private_default(),
            }
        };
        let chain = self.rd(|db| db.history_in(key, scope))?;
        let list = PyList::empty_bound(py);
        for (i, m) in chain.iter().enumerate() {
            let d_obj = memory_to_dict(py, m)?;
            let d = d_obj.downcast_bound::<PyDict>(py)?;
            d.set_item("state", if i == 0 { "live" } else { "superseded" })?;
            list.append(d)?;
        }
        Ok(list.into_any().unbind())
    }

    /// Phase 12.7a: ingest a batch of turns into `thread_id`'s archive.
    ///
    /// `turns` is a list of dicts; each dict needs `turn_id` (str),
    /// `role` (str), `content` (str) and may carry `timestamp` (int).
    /// Idempotent per `turn_id`. Returns a dict `{added_records,
    /// skipped_existing_turns, chunked_turns, truncated_turns}`.
    /// Requires `set_embedder` first.
    #[pyo3(signature = (thread_id, turns))]
    fn ingest_thread(
        &mut self,
        py: Python<'_>,
        thread_id: &str,
        turns: Vec<Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        let mut rust_turns: Vec<ThreadTurn> = Vec::with_capacity(turns.len());
        for (i, d) in turns.iter().enumerate() {
            let turn_id: String = d
                .get_item("turn_id")?
                .ok_or_else(|| {
                    PyValueError::new_err(format!("turns[{i}]: missing required key 'turn_id'"))
                })?
                .extract()?;
            let role: String = d
                .get_item("role")?
                .ok_or_else(|| {
                    PyValueError::new_err(format!("turns[{i}]: missing required key 'role'"))
                })?
                .extract()?;
            let content: String = d
                .get_item("content")?
                .ok_or_else(|| {
                    PyValueError::new_err(format!("turns[{i}]: missing required key 'content'"))
                })?
                .extract()?;
            let timestamp: Option<i64> = d.get_item("timestamp")?.and_then(|t| t.extract().ok());
            rust_turns.push(ThreadTurn {
                turn_id,
                role,
                content,
                timestamp,
            });
        }
        let report = self.wr(|db| db.ingest_thread(thread_id, &rust_turns))?;
        let out = PyDict::new_bound(py);
        out.set_item("added_records", report.added_records)?;
        out.set_item("skipped_existing_turns", report.skipped_existing_turns)?;
        out.set_item("chunked_turns", report.chunked_turns)?;
        out.set_item("truncated_turns", report.truncated_turns)?;
        Ok(out.into_any().unbind())
    }

    /// Export a thread's archive in the ingest shape (12.7d): a list of
    /// `{turn_id, role, content, timestamp}` dicts in turn order, one per
    /// turn (a long turn's chunks joined), plus `sha256` and
    /// `original_length` on a truncated tool result. The same shape as
    /// MCP `thread_export` and `mnemo thread export`, so
    /// `db.ingest_thread(t, db.thread_export(t))` adds nothing.
    #[pyo3(signature = (thread_id))]
    fn thread_export(&mut self, py: Python<'_>, thread_id: &str) -> PyResult<PyObject> {
        let turns = self.rd(|db| db.thread_export_turns(thread_id))?;
        let list = PyList::empty_bound(py);
        for t in &turns {
            list.append(json_to_py(py, &t.to_json())?)?;
        }
        Ok(list.into_any().unbind())
    }

    /// v0.29.0 (`REV-037.1`, `REV-038.1`): lexical / hybrid search over
    /// non-marker archived thread turns returning compact snippets plus optional
    /// sanitized preceding-turn context (`context_turns` in `0..=3`, default `0`).
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (query, *, thread=None, top_k=10, max_bytes=0,
                        visibility=None, context_turns=0, query_vector=None))]
    fn thread_search(
        &mut self,
        py: Python<'_>,
        query: String,
        thread: Option<String>,
        top_k: usize,
        max_bytes: usize,
        visibility: Option<Vec<String>>,
        context_turns: usize,
        query_vector: Option<Vec<f32>>,
    ) -> PyResult<PyObject> {
        let mut req = mnemo_core::ThreadSearchRequest::new(query)
            .top_k(top_k)
            .max_bytes(max_bytes)
            .visibility(vis_arg(visibility)?)
            .context_turns(context_turns);
        if let Some(t) = thread {
            req = req.thread(t);
        }
        if let Some(v) = query_vector {
            req = req.with_vector(v);
        }
        let hits = self.rd_nogil(py, |db| db.thread_search(&req))?;
        let list = PyList::empty_bound(py);
        for h in &hits {
            let val = serde_json::to_value(h).map_err(|e| {
                PyRuntimeError::new_err(format!("thread_search serialize failed: {e}"))
            })?;
            list.append(json_to_py(py, &val)?)?;
        }
        Ok(list.into_any().unbind())
    }

    /// Phase 12.7a: soft-delete every record in a thread's archive.
    /// Returns the number of records marked deleted. `db.compact()`
    /// (or `mnemo compact`) reclaims the space permanently.
    #[pyo3(signature = (thread_id))]
    fn thread_forget(&mut self, thread_id: &str) -> PyResult<usize> {
        self.wr(|db| db.thread_forget(thread_id))
    }

    /// Phase 12.7b: add an essence section item.
    ///
    /// `section` is one of `intent`, `conventions`, `decisions`,
    /// `state`, `open`, `next`, `lessons`. Timeline entries use
    /// [`essence_append`]. Pass `thread=<id>` for a thread-scoped
    /// item, or `project=True` for a project-scoped one; exactly
    /// one of those is required. `refs` is an optional list of
    /// free-form strings. Returns the new record's ULID string.
    #[pyo3(signature = (section, text, *, thread=None, project=false, refs=None))]
    fn essence_add(
        &mut self,
        section: &str,
        text: &str,
        thread: Option<String>,
        project: bool,
        refs: Option<Vec<String>>,
    ) -> PyResult<String> {
        let section = EssenceSection::parse(section)
            .ok_or_else(|| PyValueError::new_err(format!("unknown section '{section}'")))?;
        if section == EssenceSection::Timeline {
            return Err(PyValueError::new_err(
                "essence_add: use essence_append for timeline entries",
            ));
        }
        let scope = essence_scope_from(thread, project)?;
        let id = self.wr(|db| db.essence_add(scope, section, text, refs))?;
        Ok(id.to_string())
    }

    /// Phase 12.7b: append a timeline entry (append-only, ≤ 600 bytes).
    #[pyo3(signature = (text, *, thread=None, project=false, refs=None))]
    fn essence_append(
        &mut self,
        text: &str,
        thread: Option<String>,
        project: bool,
        refs: Option<Vec<String>>,
    ) -> PyResult<String> {
        let scope = essence_scope_from(thread, project)?;
        let id = self.wr(|db| db.essence_append_timeline(scope, text, refs))?;
        Ok(id.to_string())
    }

    /// Phase 12.7b: update an essence section item's text (and optional
    /// refs). Returns a dict `{"id", "outcome"}` with outcome
    /// `"updated"` or `"unchanged"`.
    #[pyo3(signature = (id, text, *, refs=None))]
    fn essence_update(
        &mut self,
        py: Python<'_>,
        id: &str,
        text: &str,
        refs: Option<Vec<String>>,
    ) -> PyResult<PyObject> {
        let ulid = Ulid::from_string(id)
            .map_err(|_| PyValueError::new_err(format!("invalid ULID '{id}'")))?;
        let outcome = self.wr(|db| db.essence_update(&ulid, text, refs))?;
        let out = PyDict::new_bound(py);
        out.set_item("id", id)?;
        out.set_item("outcome", write_outcome_str(outcome))?;
        Ok(out.into_any().unbind())
    }

    /// Phase 12.7b: resolve a section item (`open → resolved`).
    /// Idempotent: resolving an already-resolved item returns
    /// `{"outcome": "unchanged"}`.
    fn essence_resolve(&mut self, py: Python<'_>, id: &str) -> PyResult<PyObject> {
        let ulid = Ulid::from_string(id)
            .map_err(|_| PyValueError::new_err(format!("invalid ULID '{id}'")))?;
        let outcome = self.wr(|db| db.essence_resolve(&ulid))?;
        let out = PyDict::new_bound(py);
        out.set_item("id", id)?;
        out.set_item("outcome", write_outcome_str(outcome))?;
        Ok(out.into_any().unbind())
    }

    /// Phase 12.7b: soft-delete an essence section item.
    fn essence_remove(&mut self, id: &str) -> PyResult<()> {
        let ulid = Ulid::from_string(id)
            .map_err(|_| PyValueError::new_err(format!("invalid ULID '{id}'")))?;
        self.wr(|db| db.essence_remove(&ulid))
    }

    /// Phase 12.7b: render the essence layer as markdown. Pass
    /// `thread=<id>` or `project=True` (mutually exclusive). `budget`
    /// defaults to 6144 bytes.
    #[pyo3(signature = (*, thread=None, project=false, budget=6144))]
    fn essence(
        &mut self,
        thread: Option<String>,
        project: bool,
        budget: usize,
    ) -> PyResult<String> {
        let scope = essence_scope_from(thread, project)?;
        self.rd(|db| db.essence(scope, budget))
    }

    /// Phase 12.7c: start a new thread that continues from a previous one.
    /// Writes an `_mnemo.kind="thread_link"` marker with `_mnemo.continues =
    /// <from>`, so a later `db.essence(thread=<new>)` pulls the prior
    /// thread's open items, `next` and last-N timeline entries ahead of the
    /// new thread's own essence. Returns the link-record ULID as a string.
    #[pyo3(signature = (new, from_))]
    fn thread_start(&mut self, new: &str, from_: &str) -> PyResult<String> {
        let id = self.wr(|db| db.thread_start(new, from_))?;
        Ok(id.to_string())
    }

    /// Phase 12.7c: atomic batch write combining facts (12.1),
    /// essence ops (12.7b) and thread archive turns (12.7a). Validates
    /// every item before staging — a single malformed op fails the whole
    /// batch with no record written — then applies all three groups and
    /// calls `flush()` once. Returns a counts dict with keys
    /// `facts_added`, `facts_superseded`, `facts_unchanged`,
    /// `essence_ops_applied`, `essence_ops_unchanged`, `turns_added`,
    /// `turns_skipped`, `turns_truncated`, `turns_chunked`.
    ///
    /// `batch` shape:
    /// ```python
    /// db.commit_deltas({
    ///     "facts": [{
    ///         "content": "...", "memory_type": "semantic",
    ///         "vector": [...],  # optional: omitted -> embedded via set_embedder
    ///         "agent_id": "a", "session_id": "s", "importance": 0.7,
    ///         "shared": False, "metadata": {...}, "key": "note:1",
    ///     }],
    ///     "essence_ops": [{"kind": "add", "thread": "t1",
    ///                      "section": "next", "text": "..."}],
    ///     "turns": [{"turn_id": "u1", "role": "user", "content": "..."}],
    ///     "thread_id": "t1",           # required when turns is non-empty
    ///     "turn_policy": "archive",    # or "drop" / "expire_after"
    ///     "turn_policy_ttl": 86400,    # required when policy is expire_after
    /// })
    /// ```
    #[pyo3(signature = (batch))]
    fn commit_deltas(&mut self, py: Python<'_>, batch: Bound<'_, PyDict>) -> PyResult<PyObject> {
        let parsed = parse_commit_batch(py, &batch)?;
        let report = if parsed.dry_run {
            self.rd(|db| db.commit_deltas(parsed))?
        } else {
            self.wr(|db| db.commit_deltas(parsed))?
        };
        commit_report_to_dict(py, &report)
    }

    /// Return all live pinned invariants in deterministic `(pin_scope, key, id)`
    /// order (v0.28.0). Never ranks out by similarity and never silently
    /// truncates: raises `InvalidArgumentError` on byte budget overflow unless
    /// `unlimited=True`.
    #[pyo3(signature = (scope=None, budget_bytes=None, unlimited=false, visibility=None))]
    fn pinned(
        &mut self,
        py: Python<'_>,
        scope: Option<String>,
        budget_bytes: Option<usize>,
        unlimited: bool,
        visibility: Option<Vec<String>>,
    ) -> PyResult<PyObject> {
        let vis = vis_arg(visibility)?;
        let report =
            self.rd(|db| db.pinned_memories(scope.as_deref(), budget_bytes, unlimited, vis))?;
        let val = serde_json::to_value(&report)
            .map_err(|e| PyRuntimeError::new_err(format!("serialize PinnedReport: {e}")))?;
        json_to_py(py, &val)
    }

    /// Inspect the active inside-brain privacy policy (v0.28.0, strictly read-only).
    /// Returns `{policy: {secrets, pii, custom_mode, custom_patterns, ignore, protect_read_only}, merge_conflict: bool}`.
    fn policy(&mut self, py: Python<'_>) -> PyResult<PyObject> {
        let (policy, merge_conflict) = self.rd(|db| db.privacy_policy_report())?;
        let pval = serde_json::to_value(&policy)
            .map_err(|e| PyRuntimeError::new_err(format!("serialize PrivacyPolicy: {e}")))?;
        let out = PyDict::new_bound(py);
        out.set_item("policy", json_to_py(py, &pval)?)?;
        out.set_item("merge_conflict", merge_conflict)?;
        Ok(out.into_any().unbind())
    }

    /// Test-only (`dev-hooks` feature, never shipped in release wheels): set
    /// inside-brain `policy.privacy` for Python pre-embed and BrainSet `:rw`
    /// union-strictest tests (`RB-028.1`).
    #[cfg(feature = "dev-hooks")]
    #[pyo3(signature = (*, secrets="off", pii="off", ignore=None))]
    fn _dev_set_policy(
        &mut self,
        secrets: &str,
        pii: &str,
        ignore: Option<Vec<String>>,
    ) -> PyResult<()> {
        let pol = mnemo_core::PrivacyPolicy {
            secrets: mnemo_core::PolicyMode::parse(secrets).map_err(to_py)?,
            pii: mnemo_core::PolicyMode::parse(pii).map_err(to_py)?,
            ignore: ignore.unwrap_or_default(),
            ..Default::default()
        };
        self.wr(|db| {
            db.set_policy(pol)?;
            db.flush()?;
            Ok(())
        })
    }

    /// Embed `query` with the registered embedder and run `recall`
    /// against the result. Mirrors the shape of `recall(query_vector,
    /// ...)` but takes a string. Raises if no embedder is registered.
    ///
    /// `n_probe` / `n_rerank` (PR ANN-1): per-query ANN index dials,
    /// matching the Rust `RecallRequest::n_probe` / `::n_rerank`
    /// builder methods. `None` (default) uses the defaults the index
    /// was built with (`IndexConfig::default` auto-formulas since
    /// v0.6.0: `n_probe = ceil(partitions / 2)`, `n_rerank = 500`;
    /// previously fixed `8` and `64`). Raise either dial for more
    /// recall at the cost of latency; drop them for the inverse. Only
    /// takes effect on a database that has an ANN index built;
    /// unindexed recall scans every live memory exactly.
    ///
    /// `keywords` / `keyword_weight` (FMT-9d, v9 files): as in `recall`.
    /// **Since v0.15 the recall is hybrid by default:** with `keywords`
    /// `None`, `query` itself is also matched by BM25 and added with weight
    /// `keyword_weight` (default 0.25 for the query's own words, 0.5 for
    /// keywords given; a `keyword_weight` passed sets both). Keywords given (identifiers the
    /// question doesn't contain) replace the query for that score, and
    /// `keywords=""` opts out (vector only). The query is embedded with
    /// `query_fn` when `set_embedder` was given one.
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (query, top_k=10, memory_types=None, agent_id=None,
                        track_access=true, n_probe=None, n_rerank=None,
                        filter=None, max_bytes=None, keywords=None,
                        keyword_weight=None, visibility=None, confirmed_only=false))]
    fn recall_text(
        slf: Py<Self>,
        py: Python<'_>,
        query: &str,
        top_k: usize,
        memory_types: Option<Vec<String>>,
        agent_id: Option<String>,
        track_access: bool,
        n_probe: Option<usize>,
        n_rerank: Option<usize>,
        filter: Option<Bound<'_, PyDict>>,
        max_bytes: Option<usize>,
        keywords: Option<String>,
        keyword_weight: Option<f32>,
        visibility: Option<Vec<String>>,
        confirmed_only: bool,
    ) -> PyResult<PyObject> {
        // PY-1 (R-001.11): take `slf: Py<Self>` so the Python-level
        // borrow drops before the embedder callback runs — same
        // pattern as `remember_text`, see the comment there.
        let embedder = {
            let s = slf.borrow(py);
            s.embedder()?
        }; // PyRef drops here
        let vector = {
            // 12.3 step 4: the query side.
            let mut vs = embedder.embed_query(&[query]).map_err(to_py)?;
            vs.pop().ok_or_else(|| {
                PyRuntimeError::new_err("embedder returned no vector for the query text")
            })?
        };
        let vis = vis_arg(visibility)?;
        let mut req = RecallRequest::new(vector)
            .visibility(vis)
            .text(query)
            .top_k(top_k)
            .track_access(track_access);
        if confirmed_only {
            req = req.confirmed_only(true);
        }
        if let Some(t) = keywords {
            req = req.keywords(t);
        }
        if let Some(w) = keyword_weight {
            req = req.keyword_weight(w).text_keyword_weight(w);
        }
        if let Some(types) = memory_types {
            let parsed: PyResult<Vec<MemoryType>> = types.iter().map(|t| parse_type(t)).collect();
            req = req.types(parsed?);
        }
        if let Some(a) = agent_id {
            req = req.agent(a);
        }
        if let Some(n) = n_probe {
            req = req.n_probe(n);
        }
        if let Some(n) = n_rerank {
            req = req.n_rerank(n);
        }
        if let Some(fd) = filter {
            req = req.filter(filter_from_py_dict(&fd)?);
        }
        let budgeted = max_bytes.is_some();
        if let Some(b) = max_bytes {
            req = req.max_bytes(b);
        }
        // PY-1 (R-001.11): release the GIL around the heavy recall
        // (ANN probe + rerank + per-hit decrypt). The subsequent
        // `memory_to_dict` loop re-enters Python so it stays outside
        // the `allow_threads` region.
        let mut s = slf.borrow_mut(py);
        let resp = s.rd_nogil(py, |db| db.recall_budgeted(&req))?;
        drop(s);
        let mut out = Vec::with_capacity(resp.hits.len());
        for h in resp.hits {
            let dict = memory_to_dict(py, &h.memory)?;
            let bound = dict.bind(py);
            bound.set_item("score", h.score)?;
            bound.set_item("similarity", h.similarity)?;
            out.push(dict);
        }
        // Phase 12.8: when `max_bytes` was set, return the wrapped
        // envelope `{hits, truncated}` so callers can tell whether
        // the budget cut anything; otherwise keep the pre-12.8 list
        // shape for backward compatibility.
        if budgeted {
            let wrap = PyDict::new_bound(py);
            let list = PyList::empty_bound(py);
            for h in out {
                list.append(h)?;
            }
            wrap.set_item("hits", list)?;
            wrap.set_item("truncated", resp.truncated)?;
            Ok(wrap.into_any().unbind())
        } else {
            let list = PyList::empty_bound(py);
            for h in out {
                list.append(h)?;
            }
            Ok(list.into_any().unbind())
        }
    }

    /// Multi-signal recall. Returns a list of result dicts, each a memory with
    /// added `score` and `similarity` keys, best first.
    ///
    /// `track_access` (default `True`) controls whether the catalog's
    /// `accessed_at` / `access_count` get bumped on the returned memories
    /// — pass `False` for a fully read-only recall that doesn't dirty the
    /// catalog, useful for batch scoring or dry-runs.
    ///
    /// `n_probe` / `n_rerank` (PR ANN-1): per-query ANN index dials.
    /// `None` (default) uses the defaults the index was built with.
    /// See [`recall_text`] for the full description.
    ///
    /// `keywords` (FMT-9d, v9 files): identifiers or exact terms to match
    /// (a version, a PR number, a function name), not the question. They
    /// are matched by BM25 and added to each candidate's similarity with
    /// weight `keyword_weight` (default 0.5): hybrid recall. Pass an empty
    /// `query` (`[]`) for keyword-only recall, which needs no embedder.
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (query, top_k=10, memory_types=None, agent_id=None,
                        track_access=true, n_probe=None, n_rerank=None,
                        filter=None, max_bytes=None, keywords=None,
                        keyword_weight=None, visibility=None, confirmed_only=false))]
    fn recall(
        &mut self,
        py: Python<'_>,
        query: Vec<f32>,
        top_k: usize,
        memory_types: Option<Vec<String>>,
        agent_id: Option<String>,
        track_access: bool,
        n_probe: Option<usize>,
        n_rerank: Option<usize>,
        filter: Option<Bound<'_, PyDict>>,
        max_bytes: Option<usize>,
        keywords: Option<String>,
        keyword_weight: Option<f32>,
        visibility: Option<Vec<String>>,
        confirmed_only: bool,
    ) -> PyResult<PyObject> {
        let mut req = RecallRequest::new(query)
            .top_k(top_k)
            .track_access(track_access)
            .visibility(vis_arg(visibility)?);
        if confirmed_only {
            req = req.confirmed_only(true);
        }
        if let Some(t) = keywords {
            req = req.keywords(t);
        }
        if let Some(w) = keyword_weight {
            req = req.keyword_weight(w);
        }
        if let Some(types) = memory_types {
            let parsed: PyResult<Vec<MemoryType>> = types.iter().map(|t| parse_type(t)).collect();
            req = req.types(parsed?);
        }
        if let Some(a) = agent_id {
            req = req.agent(a);
        }
        if let Some(n) = n_probe {
            req = req.n_probe(n);
        }
        if let Some(n) = n_rerank {
            req = req.n_rerank(n);
        }
        if let Some(fd) = filter {
            req = req.filter(filter_from_py_dict(&fd)?);
        }
        let budgeted = max_bytes.is_some();
        if let Some(b) = max_bytes {
            req = req.max_bytes(b);
        }
        // PY-1 (R-001.11): same GIL release as `recall_text`.
        let resp = self.rd_nogil(py, |db| db.recall_budgeted(&req))?;
        let mut out = Vec::with_capacity(resp.hits.len());
        for h in resp.hits {
            let dict = memory_to_dict(py, &h.memory)?;
            let bound = dict.bind(py);
            bound.set_item("score", h.score)?;
            bound.set_item("similarity", h.similarity)?;
            out.push(dict);
        }
        if budgeted {
            let wrap = PyDict::new_bound(py);
            let list = PyList::empty_bound(py);
            for h in out {
                list.append(h)?;
            }
            wrap.set_item("hits", list)?;
            wrap.set_item("truncated", resp.truncated)?;
            Ok(wrap.into_any().unbind())
        } else {
            let list = PyList::empty_bound(py);
            for h in out {
                list.append(h)?;
            }
            Ok(list.into_any().unbind())
        }
    }

    /// Exact nearest-neighbour search; returns `(memory_dict, similarity)`
    /// pairs. Always exact — the ground-truth baseline for `recall`.
    #[pyo3(signature = (query, top_k=10))]
    fn search(
        &mut self,
        py: Python<'_>,
        query: Vec<f32>,
        top_k: usize,
    ) -> PyResult<Vec<(PyObject, f32)>> {
        // PY-1 (R-001.11): release the GIL around the exact scan.
        let hits = self.rd_nogil(py, |db| db.search(&query, top_k, Metric::Cosine))?;
        let mut out = Vec::with_capacity(hits.len());
        for (m, sim) in hits {
            out.push((memory_to_dict(py, &m)?, sim));
        }
        Ok(out)
    }

    /// Fetch one memory by id; raises `RuntimeError` if it does not exist.
    fn get(&mut self, py: Python<'_>, id: &str) -> PyResult<PyObject> {
        let id = parse_id(id)?;
        let m = self.rd(|db| db.get(&id))?;
        memory_to_dict(py, &m)
    }

    /// v0.26.0 / v0.27.0: promote an `[Unconfirmed]` or `[Hypothesis]` fact
    /// (by ULID or live key) to an authoritative confirmed `[Fact]`.
    #[pyo3(signature = (id_or_key, *, refs=None, confirmed_by=None, confirmed_via="cli"))]
    fn confirm(
        &mut self,
        py: Python<'_>,
        id_or_key: &str,
        refs: Option<Vec<String>>,
        confirmed_by: Option<String>,
        confirmed_via: &str,
    ) -> PyResult<PyObject> {
        let mut co = mnemo_core::ConfirmOpts::via(confirmed_via);
        if let Some(r) = refs {
            co = co.refs(r);
        }
        if let Some(by) = confirmed_by {
            co = co.by(by);
        }
        let m = self.wr(|db| db.confirm_memory(id_or_key, co))?;
        memory_to_dict(py, &m)
    }

    /// v0.26.0 / v0.27.0: explain decision provenance & supersession lineage
    /// for a file ref, key, ULID, or question. Enforces `VisibilitySet::DEFAULT`,
    /// the strict `[Unknown]` gate, and secret/home-path redaction.
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (target, *, as_of=None, between=None, budget_bytes=6144, workdir=None, agent_id=None))]
    fn why(
        &mut self,
        py: Python<'_>,
        target: &str,
        as_of: Option<i64>,
        between: Option<String>,
        budget_bytes: usize,
        workdir: Option<String>,
        agent_id: Option<String>,
    ) -> PyResult<PyObject> {
        let mut opts = mnemo_core::WhyOptions::new(target).budget(budget_bytes);
        if let Some(ts) = as_of {
            opts = opts.as_of(ts);
        }
        if let Some(ref b) = between {
            let (s, e) = mnemo_core::parse_between(b).map_err(to_py)?;
            opts = opts.between(s, e);
        }
        if let Some(ref dir) = workdir {
            opts = opts.workdir(std::path::PathBuf::from(dir));
        }
        if let Some(ref aid) = agent_id {
            opts = opts.agent_id(aid.clone());
        }
        let report = self.rd_nogil(py, |db| db.why(&opts))?;
        why_report_to_py(py, report, budget_bytes)
    }

    /// v0.26.0 / v0.27.0: generate a strictly read-only, privacy-safe Markdown
    /// decision brief (`VisibilitySet::DEFAULT`, excludes `private` records and
    /// raw turns, redacts secrets and home paths).
    #[pyo3(signature = (*, since=None, ref_prefix=None, pr=false, budget_bytes=8192, workdir=None))]
    fn brief(
        &mut self,
        py: Python<'_>,
        since: Option<String>,
        ref_prefix: Option<String>,
        pr: bool,
        budget_bytes: usize,
        workdir: Option<String>,
    ) -> PyResult<PyObject> {
        let mut opts = mnemo_core::BriefOptions::default()
            .pr(pr)
            .budget(budget_bytes);
        if let Some(ref s) = since {
            opts = opts.since(s);
        }
        if let Some(ref p) = ref_prefix {
            opts = opts.ref_prefix(p);
        }
        if let Some(ref dir) = workdir {
            opts = opts.workdir(std::path::PathBuf::from(dir));
        }
        let mut report = self.rd_nogil(py, |db| db.brief(&opts))?;
        let (markdown, trunc) = report.render_markdown(budget_bytes);
        report.truncated = report.truncated || trunc;
        let mut val = serde_json::to_value(&report)
            .map_err(|e| PyRuntimeError::new_err(format!("serialize BriefReport: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert("markdown".into(), serde_json::Value::String(markdown));
        }
        json_to_py(py, &val)
    }

    /// Render the brain deterministically into 5 interlinked, timestamp-free,
    /// Obsidian- and GitHub-compatible Markdown wiki files (`index.md`,
    /// `decisions.md`, `dead-ends.md`, `invariants.md`, `hypotheses.md`).
    ///
    /// Strictly read-only (`VisibilitySet::DEFAULT`, omitting `private`
    /// records and unverified `SECURITY` findings, redacting secrets/PII).
    /// Returns `{"files": {filename: markdown}, "counts": {...}}`.
    fn render_wiki(&mut self, py: Python<'_>) -> PyResult<PyObject> {
        let res = self.rd_nogil(py, mnemo_core::render_wiki)?;
        let val = serde_json::to_value(&res)
            .map_err(|e| PyRuntimeError::new_err(format!("serialize WikiRenderResult: {e}")))?;
        json_to_py(py, &val)
    }

    /// Soft-delete a memory by id.
    fn delete(&mut self, id: &str) -> PyResult<()> {
        let id = parse_id(id)?;
        self.wr(|db| db.delete(&id))
    }

    /// Enumerate every live (non-deleted, non-expired) memory as a
    /// list of dicts matching the shape of `get`/`recall` results.
    /// Order matches the on-disk catalog (roughly insertion order,
    /// minus deletions). Reads decrypt every record page — cheap
    /// for a small store, O(n) for a large one.
    fn memories(&mut self, py: Python<'_>) -> PyResult<Vec<PyObject>> {
        let mut out = Vec::new();
        for m in self.rd(|db| db.memories())? {
            out.push(memory_to_dict(py, &m)?);
        }
        Ok(out)
    }

    /// Number of live (non-deleted) memories.
    fn __len__(&mut self) -> PyResult<usize> {
        self.rd(|db| Ok(db.len()))
    }

    /// Embedding dimensionality this database was created with. Also
    /// available via `stats()["dimensions"]`; exposed as its own
    /// method for callers who only need the number and want to skip
    /// the full stats dict.
    fn dimensions(&mut self) -> PyResult<usize> {
        self.rd(|db| Ok(db.dimensions()))
    }

    /// Persist all pending changes as one atomic transaction.
    ///
    /// PY-1 (R-001.11): releases the GIL during the flush so another
    /// Python thread can make progress. A flush is the hot I/O path
    /// (WAL commit + checkpoint + 3 fsyncs since DUR-1), and under the
    /// pre-PY-1 "GIL held for the whole call" shape, a single
    /// background `db.flush()` would stall every other Python thread
    /// for the duration.
    ///
    /// On a shared handle (`shared=True`) every write has committed before
    /// it returned, so this does nothing.
    fn flush(&mut self, py: Python<'_>) -> PyResult<()> {
        if self.is_shared() {
            return Ok(());
        }
        self.wr_nogil(py, |db| db.flush())
    }

    /// Flush pending writes, then release the Rust core — which drops
    /// the OS file handle **and** the exclusive lock the writable
    /// handle holds. After `close()` the Python object is still alive
    /// but every method raises `RuntimeError: database is closed`;
    /// `close()` itself is idempotent.
    ///
    /// PY-1 (SEC-1 reproduction entry 2026-11-01 VERIFIED): pre-PY-1
    /// `close()` only called `Core::close`, which then flushed but held
    /// the handle, so `db.close()` followed by `reopen(path)` in the same
    /// process raised `Locked` until Python's GC collected the object.
    /// The core is wrapped in `Option`, and `close` `take()`s it and hands
    /// it to `Core::close`, which (since REFAC-1) consumes it and releases
    /// the lock before returning.
    ///
    /// A shared handle holds no lock between calls; closing it drops the
    /// passphrase it kept (zeroized) and any access statistics no write
    /// has applied yet.
    fn close(&mut self) -> PyResult<()> {
        match self.inner.take() {
            // `Core::close` consumes the core (REFAC-1): it flushes a
            // writable handle (a read-only one has nothing to persist),
            // then drops it, closing the file and releasing the OS
            // advisory lock synchronously.
            Some(Handle::Plain(core)) => core.close().map_err(to_py)?,
            Some(Handle::Shared(s)) => s.close().map_err(to_py)?,
            None => {}
        }
        Ok(())
    }

    /// Decrypt and re-validate every live record; returns the count checked.
    ///
    /// PY-1 (R-001.11): releases the GIL — `verify` decrypts every
    /// live memory and every live cache entry (FIX-1 R-001.1), which
    /// is O(N) AES-GCM on a potentially-large corpus.
    fn verify(&mut self, py: Python<'_>) -> PyResult<usize> {
        self.rd_nogil(py, |db| db.verify())
    }

    /// RB-015.1 (v0.19.1): read the persisted ANN index from disk, apart
    /// from the records `verify` checks. A dict: `status` is `"none"`,
    /// `"ok"` (with `vectors` and `delta_runs`), `"unknown-layout"` (with
    /// `layout`: a newer build wrote it) or `"damaged"` (with `error`).
    /// The index is derived data: when it's damaged the memories are
    /// intact, recall scans exactly, and `rebuild_index` replaces it.
    /// Releases the GIL.
    fn verify_index<'py>(&mut self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let check = self.rd_nogil(py, |db| db.verify_index())?;
        let d = PyDict::new_bound(py);
        match check {
            mnemo_core::IndexCheck::None => d.set_item("status", "none")?,
            mnemo_core::IndexCheck::Ok {
                vectors,
                delta_runs,
            } => {
                d.set_item("status", "ok")?;
                d.set_item("vectors", vectors)?;
                d.set_item("delta_runs", delta_runs)?;
            }
            mnemo_core::IndexCheck::UnknownLayout(layout) => {
                d.set_item("status", "unknown-layout")?;
                d.set_item("layout", layout)?;
            }
            mnemo_core::IndexCheck::Damaged(error) => {
                d.set_item("status", "damaged")?;
                d.set_item("error", error)?;
            }
            _ => d.set_item("status", "unknown")?,
        }
        Ok(d)
    }

    /// What the handle warns about once: for a shared handle (12.4), a
    /// sidecar directory it can't use, a synced folder, an allowed network
    /// filesystem; for any handle (12.3), a passphrase on raw-key KDF
    /// parameters, with the fix. Each is also raised as a `UserWarning`
    /// when the handle opens.
    fn notices(&self) -> PyResult<Vec<String>> {
        Ok(match self.handle_ref()? {
            Handle::Shared(s) => s.notices().to_vec(),
            Handle::Plain(c) => c.notices().to_vec(),
        })
    }

    /// After a successful `rekey` or `rekey_with_key`, what couldn't be
    /// scrubbed of the old key wrap, or `None` if it all was (RB-005.3).
    /// The rekey took effect either way; to be sure the old secret opens
    /// nothing, compact the file. The `RuntimeWarning` the rekey raises says
    /// the same; this is for code that runs with warnings filtered. Each
    /// rekey resets it.
    fn rekey_cleanup_error(&self) -> PyResult<Option<String>> {
        Ok(match self.handle_ref()? {
            Handle::Plain(c) => c.rekey_cleanup_error().map(str::to_owned),
            Handle::Shared(s) => s.rekey_cleanup_error().map(str::to_owned),
        })
    }

    /// Whether this handle was opened with `shared=True`.
    #[getter]
    fn shared(&self) -> bool {
        self.is_shared()
    }

    /// Give a shared handle a new cancel token for its later calls, or
    /// `None` for none. Raises `ValueError` on a plain handle.
    #[pyo3(signature = (token))]
    fn set_cancel(&mut self, token: Option<CancelToken>) -> PyResult<()> {
        match self.handle()? {
            Handle::Shared(s) => {
                s.set_cancel(token.map(|t| t.inner));
                Ok(())
            }
            Handle::Plain(_) => Err(PyValueError::new_err(
                "set_cancel is for a shared handle (open(..., shared=True))",
            )),
        }
    }

    /// Change the passphrase. Cheap: re-derives the KEK and re-wraps
    /// the DEK; the encrypted pages themselves are never rewritten,
    /// so this is O(1) in database size. Flushes any pending writes
    /// before rotating.
    ///
    /// `fast=True` uses `KdfParams::fast()` — the cheap Argon2 params
    /// intended for tests only, never for a real passphrase. Production
    /// callers leave it `False`: the new passphrase then keeps the file's
    /// parameters, and never gets less than the full ones
    /// (`KdfParams::secure()`), even on a file made with a key.
    ///
    /// If it raises, the old secret is still in force, including after later
    /// writes; the one exception is an error that says the file may open with
    /// either secret. If it returns but couldn't scrub every copy of the old
    /// key wrap, it emits a `RuntimeWarning` saying what was left. A
    /// `RuntimeWarning` from this call means it succeeded: the new secret is
    /// in force. Where warnings are errors (`-W error`), the warning goes to
    /// `sys.unraisablehook` instead, and the call still returns normally.
    #[pyo3(signature = (new_passphrase, fast=false))]
    fn rekey(&mut self, py: Python<'_>, new_passphrase: &str, fast: bool) -> PyResult<()> {
        // FIX-1 R-001.5: `fast=False` now really does "inherit the
        // file's original protection level" as the docstring promises.
        // Pre-FIX-1 it reached for `KdfParams::default()` instead of
        // the file's actual params, so a file created with stronger
        // (or weaker) KDF cost silently reset to the engine defaults
        // on every rekey.
        // 12.3 (the keys note, section 1, rule 1): never below `secure()`.
        let kdf = if fast {
            KdfParams::fast()
        } else {
            self.rd(|db| Ok(db.kdf_params()))?.for_passphrase()
        };
        // PY-1 (R-001.11): release the GIL — `rekey` runs Argon2id,
        // which on default parameters (`KdfParams::secure`) takes
        // ~50–100 ms. Holding the GIL for that stalls every other
        // Python thread for no reason.
        let h = self.handle()?;
        let left = py
            .allow_threads(|| match h {
                Handle::Plain(c) => c
                    .rekey(new_passphrase, kdf)
                    .map(|_| c.rekey_cleanup_error().map(str::to_owned)),
                // 12.4: one write window, and the kept secret follows.
                Handle::Shared(s) => s
                    .rekey(new_passphrase, kdf)
                    .map(|_| s.rekey_cleanup_error().map(str::to_owned)),
            })
            .map_err(to_py)?;
        warn_rekey_cleanup(py, left.as_deref());
        Ok(())
    }

    /// Switch this database to (or rotate) a raw 256-bit key (32 bytes, e.g.
    /// from `mnemo.generate_key()` held in an OS keychain). Records the
    /// minimal Argon2id parameters, so later `open_with_key` calls skip the
    /// KDF cost. Only the wrapped data key changes.
    ///
    /// If it raises, the old secret is still in force, including after later
    /// writes; the one exception is an error that says the file may open with
    /// either secret. If it returns but couldn't scrub every copy of the old
    /// key wrap, it emits a `RuntimeWarning` saying what was left. A
    /// `RuntimeWarning` from this call means it succeeded: the new secret is
    /// in force. Where warnings are errors (`-W error`), the warning goes to
    /// `sys.unraisablehook` instead, and the call still returns normally.
    fn rekey_with_key(&mut self, py: Python<'_>, key: &[u8]) -> PyResult<()> {
        let key = key_from_bytes(key)?;
        let h = self.handle()?;
        let left = py
            .allow_threads(|| match h {
                Handle::Plain(c) => c
                    .rekey_with_key(&key)
                    .map(|_| c.rekey_cleanup_error().map(str::to_owned)),
                Handle::Shared(s) => s
                    .rekey_with_key(&key)
                    .map(|_| s.rekey_cleanup_error().map(str::to_owned)),
            })
            .map_err(to_py)?;
        warn_rekey_cleanup(py, left.as_deref());
        Ok(())
    }

    /// Return the database's self-describing onboarding memories (those tagged
    /// `metadata.area = "onboarding"`), sorted by importance descending then
    /// created_at ascending. This is the engine-level entry point for a
    /// fresh agent to learn what the file is, which embedder it expects, and
    /// any other conventions the file's author chose to record — all without
    /// needing any external documentation. Each entry is returned as a dict
    /// matching the shape of `recall`/`get` results.
    #[pyo3(signature = (*, visibility=None))]
    fn about(
        &mut self,
        py: Python<'_>,
        visibility: Option<Vec<String>>,
    ) -> PyResult<Vec<PyObject>> {
        let vis = vis_arg(visibility)?;
        let mut out = Vec::new();
        for m in self.rd(move |db| db.about_in(vis))? {
            out.push(memory_to_dict(py, &m)?);
        }
        Ok(out)
    }

    /// The `n` most recently written live memories, newest first (12.2;
    /// what the MCP resource `mnemo://recent` lists). Facts only: no thread
    /// turns, essence items, thread links or onboarding records, and nothing
    /// superseded or expired. A keyed replacement counts from when it was
    /// written; an in-place `update` keeps its `created_at`. Not counted as
    /// an access. Each entry is a dict shaped like `recall`/`get` results.
    #[pyo3(signature = (n = 20))]
    fn recent(&mut self, py: Python<'_>, n: usize) -> PyResult<Vec<PyObject>> {
        let mut out = Vec::new();
        for m in self.rd(|db| db.recent(n))? {
            out.push(memory_to_dict(py, &m)?);
        }
        Ok(out)
    }

    /// The project essence for the `about` briefing (12.7d): the markdown
    /// render of the file's project-scope essence at the default budget,
    /// or `None` when there is none. `mnemo about` and MCP `about` append
    /// it after the manifest; this returns it on its own.
    fn about_essence(&mut self) -> PyResult<Option<String>> {
        self.rd(|db| db.about_essence())
    }

    /// Insert the canonical scaffold manifest into this database. Mirrors what
    /// `mnemo init` does by default — useful when you create a database
    /// programmatically via `mnemo.open(path, pp, dimensions=N)` and want the
    /// same self-describing-by-default behavior. Returns the new memory's
    /// ULID as a string. Does not flush.
    fn insert_default_manifest(&mut self) -> PyResult<String> {
        // FIX-1 R-001.8 part 1: use the O(1) `dimensions()` accessor
        // instead of `stats().dimensions`. `stats()` historically
        // walked every live memory to build the agent list (fixed in
        // this PR too, but either way this call site never needed
        // more than the dimension field).
        let id = self.wr(|db| {
            let manifest = Memory::scaffold_manifest(db.dimensions());
            db.remember(manifest)
        })?;
        Ok(id.to_string())
    }

    /// Build the IVF+PQ approximate index; `recall` then runs sub-linearly.
    ///
    /// PY-1 (R-001.11): releases the GIL — building an ANN index runs
    /// k-means clustering + PQ codebook training over every live
    /// vector, which is multi-second on 1M-vector corpora.
    fn build_index(&mut self, py: Python<'_>) -> PyResult<()> {
        self.wr_nogil(py, |db| db.build_index().map(|_| ()))
    }

    /// Rebuild the ANN index from scratch using the auto-defaults for
    /// the current corpus size — re-clusters centroids and retrains
    /// the PQ codebook, undoing the cluster drift that accumulates as
    /// memories are inserted against fixed centroids. This is the
    /// command the v0.6.0 upgrade note tells users to run after
    /// upgrading from v0.5.x so an index built under the old
    /// `pq_subspaces=48` defaults picks up the ANN-1.1 formulas
    /// (`pq_subspaces = dims/4`, size-aware `n_probe` / `n_rerank`).
    ///
    /// BP.1: new in v0.6.1 — before, Python had no rebuild command and
    /// the CHANGELOG's `rebuild_index()` reference raised
    /// `AttributeError`. Works the same way as the CLI's
    /// `mnemo index <file> --rebuild`. Does not flush — call `flush()`
    /// yourself to persist the new index.
    ///
    /// Releases the GIL during the rebuild, same as `build_index`.
    fn rebuild_index(&mut self, py: Python<'_>) -> PyResult<()> {
        self.wr_nogil(py, |db| db.rebuild_index().map(|_| ()))
    }

    /// Drop the approximate index; recall reverts to exact scan.
    fn drop_index(&mut self) -> PyResult<()> {
        self.wr(|db| {
            db.drop_index();
            Ok(())
        })
    }

    /// Whether an approximate index is currently loaded.
    fn has_index(&mut self) -> PyResult<bool> {
        self.rd(|db| Ok(db.has_index()))
    }

    /// List restorable snapshots — one dict per committed transaction.
    fn snapshots(&mut self, py: Python<'_>) -> PyResult<Vec<PyObject>> {
        let mut out = Vec::new();
        for s in self.rd(|db| Ok(db.snapshots()))? {
            let d = PyDict::new_bound(py);
            d.set_item("txn_id", s.txn_id)?;
            d.set_item("created_at", s.created_at)?;
            d.set_item("memory_count", s.memory_count)?;
            out.push(d.into_any().unbind());
        }
        Ok(out)
    }

    /// Restore the database to the snapshot from transaction `txn_id`.
    fn restore_to(&mut self, py: Python<'_>, txn_id: u64) -> PyResult<PyObject> {
        let info = self.wr(|db| db.restore_to(txn_id))?;
        let d = PyDict::new_bound(py);
        d.set_item("txn_id", info.txn_id)?;
        d.set_item("created_at", info.created_at)?;
        d.set_item("memory_count", info.memory_count)?;
        Ok(d.into_any().unbind())
    }

    /// Restore to the latest snapshot committed at or before `unix_secs`.
    fn restore_to_time(&mut self, py: Python<'_>, unix_secs: i64) -> PyResult<PyObject> {
        let info = self.wr(|db| db.restore_to_time(unix_secs))?;
        let d = PyDict::new_bound(py);
        d.set_item("txn_id", info.txn_id)?;
        d.set_item("created_at", info.created_at)?;
        d.set_item("memory_count", info.memory_count)?;
        Ok(d.into_any().unbind())
    }

    /// Bound the page cache to `pages` decrypted pages.
    fn set_cache_capacity(&mut self, pages: usize) -> PyResult<()> {
        // Per handle; a shared handle keeps it across reloads.
        self.rd(|db| {
            db.set_cache_capacity(pages);
            Ok(())
        })
    }

    /// Page-cache occupancy as `(pages_cached, capacity)`. Renamed from
    /// `cache_stats` in v0.4.0 to make room for the result-cache
    /// `cache_stats(namespace)` from Phase 10.1.
    fn page_cache_stats(&mut self) -> PyResult<(usize, usize)> {
        self.rd(|db| Ok(db.page_cache_stats()))
    }

    /// Override the snapshot-manifest retention cap on this open handle.
    /// `0` disables the cap (retain every snapshot forever); any positive
    /// value keeps the most-recent N and prunes the rest on the next
    /// `flush()`. Defaults at open are inherited from
    /// `MnemoConfig::max_snapshots` (256). See the Rust-side
    /// `Mnemo::set_max_snapshots` docs.
    fn set_max_snapshots(&mut self, max: usize) -> PyResult<()> {
        // A file-wide setting: a shared handle refuses it (UnsupportedError).
        self.rd(|db| {
            db.set_max_snapshots(max);
            Ok(())
        })
    }

    /// FMT-9b (v9 files): keep the fp16 vector column in memory while it
    /// takes at most `bytes` (default 96 MiB, about 125K vectors at 384
    /// dims). Above it, recall reads vectors through the page cache: less
    /// memory, slower recall. Applies to this handle only. See the
    /// Rust-side `Mnemo::set_vector_cache_budget` docs.
    fn set_vector_cache_budget(&mut self, bytes: usize) -> PyResult<()> {
        self.rd(|db| {
            db.set_vector_cache_budget(bytes);
            Ok(())
        })
    }

    /// FMT-9e: compress v9 thread turns once they're older than `secs`
    /// (default 7 days; `0` compresses every turn at write). Applies to
    /// this handle only. See the Rust-side `Mnemo::set_turn_compress_after`
    /// docs.
    fn set_turn_compress_after(&mut self, secs: u64) -> PyResult<()> {
        self.rd(|db| {
            db.set_turn_compress_after(secs);
            Ok(())
        })
    }

    /// 13a: stamp `_mnemo.author` = `name` on each new record this handle
    /// writes (`None` stops it). Unproven until signed authorship. This
    /// handle only; nothing is written.
    #[pyo3(signature = (name))]
    fn set_author(&mut self, name: Option<String>) -> PyResult<()> {
        if let Some(n) = &name {
            if !mnemo_core::valid_agent_id(n) {
                return Err(PyValueError::new_err(format!(
                    "{n:?} isn't an agent id: 1 to 64 of letters, digits, '.', '_' and '-'"
                )));
            }
        }
        match self.handle()? {
            Handle::Plain(c) => c.set_author(name),
            Handle::Shared(s) => s.set_author(name),
        }
        Ok(())
    }

    /// 13a (13.1): post a message to `to` (an agent id, `role:<role>`, or
    /// `all`). The sender is `sender`, else this handle's author
    /// (`set_author`). Returns a dict with `id`, `conversation`, `hops`.
    #[pyo3(signature = (to, subject, body="", *, refs=None, conversation=None, sender=None, role=None))]
    #[allow(clippy::too_many_arguments)]
    fn post(
        &mut self,
        py: Python<'_>,
        to: String,
        subject: String,
        body: &str,
        refs: Option<Vec<String>>,
        conversation: Option<String>,
        sender: Option<String>,
        role: Option<String>,
    ) -> PyResult<PyObject> {
        let body = body.to_string();
        let refs = refs.unwrap_or_default();
        let m = self.wr(move |db| {
            db.post(
                &to,
                &subject,
                &body,
                &refs,
                conversation.as_deref(),
                sender.as_deref(),
                role.as_deref(),
            )
        })?;
        message_dict(py, &m)
    }

    /// 13a (13.1): the messages for `agent`, its `role` or everyone, oldest
    /// first, leaving out its own; with `unread_only` (the default) only
    /// those not yet acked. Reads only: `mark_seen` records that they were
    /// shown. A list of dicts.
    #[pyo3(signature = (agent=None, role=None, *, unread_only=true, visibility=None))]
    fn inbox(
        &mut self,
        py: Python<'_>,
        agent: Option<String>,
        role: Option<String>,
        unread_only: bool,
        visibility: Option<Vec<String>>,
    ) -> PyResult<Vec<PyObject>> {
        let vis = vis_arg(visibility)?;
        let msgs =
            self.rd(move |db| db.inbox_in(agent.as_deref(), role.as_deref(), unread_only, vis))?;
        msgs.iter().map(|m| message_dict(py, m)).collect()
    }

    /// 13a (13.6): the stale records, oldest first: dicts with `id`, `what`
    /// (`essence state`, `task active`, `message unread`, `fact`, ...),
    /// `since`, `text`, `whose` and `visibility`. Private records only when
    /// `visibility` asks (`["private"]`, `["all"]`).
    #[pyo3(signature = (*, visibility=None))]
    fn stale(
        &mut self,
        py: Python<'_>,
        visibility: Option<Vec<String>>,
    ) -> PyResult<Vec<PyObject>> {
        let vis = vis_arg(visibility)?;
        let rows = self.rd(|db| db.stale())?;
        rows.iter()
            .filter(|r| vis.shows_level(&r.visibility))
            .map(|r| {
                let d = PyDict::new_bound(py);
                d.set_item("id", r.id.to_string())?;
                d.set_item("what", &r.what)?;
                d.set_item("since", r.since)?;
                d.set_item("text", &r.text)?;
                d.set_item("whose", r.whose.clone())?;
                d.set_item("visibility", &r.visibility)?;
                Ok(d.into_any().unbind())
            })
            .collect()
    }

    /// 13a (ABOUT-COUNT): the live records by kind: a dict with `facts`,
    /// `turns`, `essence`, `coordination` and (v0.21.0) `tombstones`, the
    /// records deletes leave, counted on their own.
    fn kind_counts(&mut self, py: Python<'_>) -> PyResult<PyObject> {
        let c = self.rd(|db| db.kind_counts())?;
        let d = PyDict::new_bound(py);
        d.set_item("facts", c.facts)?;
        d.set_item("turns", c.turns)?;
        d.set_item("essence", c.essence)?;
        d.set_item("coordination", c.coordination)?;
        d.set_item("tombstones", c.tombstones)?;
        Ok(d.into_any().unbind())
    }

    /// 13a (13.1b): mark these message ids `seen`. Returns how many changed.
    fn mark_seen(&mut self, ids: Vec<String>) -> PyResult<usize> {
        let ids = ids
            .iter()
            .map(|i| {
                Ulid::from_string(i)
                    .map_err(|_| PyValueError::new_err(format!("invalid ULID '{i}'")))
            })
            .collect::<PyResult<Vec<_>>>()?;
        self.wr(move |db| db.mark_seen(&ids))
    }

    /// 13a (13.1): ack a message, with an optional note. Returns `"acked"`
    /// or `"unchanged"`.
    #[pyo3(signature = (id, note=None, *, by=None))]
    fn ack(
        &mut self,
        id: &str,
        note: Option<String>,
        by: Option<String>,
    ) -> PyResult<&'static str> {
        let ulid = Ulid::from_string(id)
            .map_err(|_| PyValueError::new_err(format!("invalid ULID '{id}'")))?;
        let o = self.wr(move |db| db.ack(&ulid, note.as_deref(), by.as_deref()))?;
        Ok(match o {
            mnemo_core::WriteOutcome::Unchanged => "unchanged",
            _ => "acked",
        })
    }

    /// 13a (13.1): queue a task, created by this handle's author. A slug
    /// that exists updates it in place. Returns `{"slug", "status",
    /// "outcome"}` (`added`, `updated` or `unchanged`).
    #[pyo3(signature = (title, body="", *, role=None, after=None, pre_approved=false, slug=None, refs=None))]
    #[allow(clippy::too_many_arguments)]
    fn task_add(
        &mut self,
        py: Python<'_>,
        title: String,
        body: &str,
        role: Option<String>,
        after: Option<Vec<String>>,
        pre_approved: bool,
        slug: Option<String>,
        refs: Option<Vec<String>>,
    ) -> PyResult<PyObject> {
        let spec = {
            let mut built = mnemo_core::TaskSpec::default();
            built.title = title;
            built.body = body.to_string();
            built.role = role;
            built.after = after.unwrap_or_default();
            built.pre_approved = pre_approved;
            built.slug = slug;
            built.refs = refs.unwrap_or_default();
            built
        };
        let (t, o) = self.wr(move |db| db.task_add(&spec))?;
        let d = PyDict::new_bound(py);
        d.set_item("slug", &t.slug)?;
        d.set_item("status", &t.status)?;
        d.set_item(
            "outcome",
            match o {
                mnemo_core::WriteOutcome::Added => "added",
                mnemo_core::WriteOutcome::Unchanged => "unchanged",
                _ => "updated",
            },
        )?;
        Ok(d.into_any().unbind())
    }

    /// 13a (13.1): take the next task for `role` as this handle's author:
    /// a dict with `task`, `token`, `expires_at` and `reclaimed_from`, or
    /// `None` when there's nothing to take.
    #[pyo3(signature = (role=None))]
    fn task_next(&mut self, py: Python<'_>, role: Option<String>) -> PyResult<Option<PyObject>> {
        let t = self.wr(move |db| db.task_next(role.as_deref()))?;
        t.map(|t| {
            let d = PyDict::new_bound(py);
            d.set_item("task", task_dict(py, &t.task)?)?;
            d.set_item("token", &t.token)?;
            d.set_item("expires_at", t.expires_at)?;
            d.set_item("reclaimed_from", t.reclaimed_from.clone())?;
            Ok(d.into_any().unbind())
        })
        .transpose()
    }

    /// 13a (13.1): move a task along or add a note: `{"outcome":
    /// "updated", "task": {...}}`, with `token`, `expires_at` and `retaken`
    /// when the owner holds the claim after it; or `{"outcome": "lost",
    /// "reason": "taken_back" | "other_token"}`.
    #[pyo3(signature = (slug, status=None, note=None, *, token=None))]
    fn task_update(
        &mut self,
        py: Python<'_>,
        slug: String,
        status: Option<String>,
        note: Option<String>,
        token: Option<String>,
    ) -> PyResult<PyObject> {
        let o = self.wr(move |db| {
            db.task_update(&slug, status.as_deref(), note.as_deref(), token.as_deref())
        })?;
        let d = PyDict::new_bound(py);
        match o {
            mnemo_core::TaskOutcome::Updated(t, claim) => {
                d.set_item("outcome", "updated")?;
                d.set_item("task", task_dict(py, &t)?)?;
                // RB-012.1: the claim the owner now holds.
                if let Some(c) = claim {
                    d.set_item("token", c.token)?;
                    d.set_item("expires_at", c.expires_at)?;
                    d.set_item("retaken", c.retaken)?;
                }
            }
            mnemo_core::TaskOutcome::Lost(why) => {
                d.set_item("outcome", "lost")?;
                d.set_item(
                    "reason",
                    match why {
                        mnemo_core::TaskLost::TakenBack => "taken_back",
                        mnemo_core::TaskLost::OtherToken => "other_token",
                    },
                )?;
            }
        }
        Ok(d.into_any().unbind())
    }

    /// 13a (13.1): the tasks, oldest first, by `status` and for `role`.
    #[pyo3(signature = (status=None, role=None))]
    fn tasks(
        &mut self,
        py: Python<'_>,
        status: Option<String>,
        role: Option<String>,
    ) -> PyResult<Vec<PyObject>> {
        let ts = self.rd(move |db| db.tasks(status.as_deref(), role.as_deref()))?;
        ts.iter().map(|t| task_dict(py, t)).collect()
    }

    /// 13a (13.1): one task by slug, or `None`.
    fn task_get(&mut self, py: Python<'_>, slug: String) -> PyResult<Option<PyObject>> {
        let t = self.rd(move |db| db.task(&slug))?;
        t.map(|t| task_dict(py, &t)).transpose()
    }

    /// v0.18.0: add a review finding, `open`, by this handle's author,
    /// under `id` (`RB-014.1`, unique). Returns it as a dict.
    #[pyo3(signature = (id, category, priority, title, body="", *, refs=None))]
    #[allow(clippy::too_many_arguments)]
    fn finding_add(
        &mut self,
        py: Python<'_>,
        id: String,
        category: String,
        priority: String,
        title: String,
        body: &str,
        refs: Option<Vec<String>>,
    ) -> PyResult<PyObject> {
        let spec = {
            let mut built = mnemo_core::FindingSpec::default();
            built.id = id;
            built.category = category;
            built.priority = priority;
            built.title = title;
            built.body = body.to_string();
            built.refs = refs.unwrap_or_default();
            built
        };
        let f = self.wr(move |db| db.finding_add(&spec))?;
        finding_dict(py, &f)
    }

    /// v0.18.0: triage a finding: `status` `accepted`, `deferred`,
    /// `rejected` or `needs-user`, with `text` (why). Returns it.
    fn finding_triage(
        &mut self,
        py: Python<'_>,
        id: String,
        status: String,
        text: String,
    ) -> PyResult<PyObject> {
        let f = self.wr(move |db| db.finding_triage(&id, &status, &text))?;
        finding_dict(py, &f)
    }

    /// v0.18.0: verify a finding against `ref` (a commit, a tag, a PR).
    /// Returns it.
    #[pyo3(name = "finding_verify", signature = (id, r#ref))]
    fn finding_verify(&mut self, py: Python<'_>, id: String, r#ref: String) -> PyResult<PyObject> {
        let f = self.wr(move |db| db.finding_verify(&id, &r#ref))?;
        finding_dict(py, &f)
    }

    /// v0.18.0: the findings, ordered by id, by `status`, `batch`,
    /// `category` and `priority`.
    #[pyo3(signature = (status=None, batch=None, category=None, priority=None))]
    fn findings(
        &mut self,
        py: Python<'_>,
        status: Option<String>,
        batch: Option<String>,
        category: Option<String>,
        priority: Option<String>,
    ) -> PyResult<Vec<PyObject>> {
        let filter = {
            let mut built = mnemo_core::FindingFilter::default();
            built.status = status;
            built.batch = batch;
            built.category = category;
            built.priority = priority;
            built
        };
        let fs = self.rd(move |db| db.findings(&filter))?;
        fs.iter().map(|f| finding_dict(py, f)).collect()
    }

    /// v0.18.0: one finding by id, or `None`.
    fn finding_get(&mut self, py: Python<'_>, id: String) -> PyResult<Option<PyObject>> {
        let f = self.rd(move |db| db.finding(&id))?;
        f.map(|f| finding_dict(py, &f)).transpose()
    }

    /// 13a (13.3): claim `topic` for this handle's author (`set_author`)
    /// for `ttl` seconds (default 900; 30 to 86400). Returns a dict:
    /// `{"status": "claimed", "token", "expires_at"}` or
    /// `{"status": "held_by", "agent", "expires_at"}`.
    #[pyo3(signature = (topic, ttl=None))]
    fn claim(&mut self, py: Python<'_>, topic: String, ttl: Option<i64>) -> PyResult<PyObject> {
        let o = self.wr(move |db| db.claim(&topic, ttl))?;
        let d = PyDict::new_bound(py);
        match o {
            mnemo_core::ClaimOutcome::Claimed { token, expires_at } => {
                d.set_item("status", "claimed")?;
                d.set_item("token", token)?;
                d.set_item("expires_at", expires_at)?;
            }
            mnemo_core::ClaimOutcome::HeldBy { agent, expires_at } => {
                d.set_item("status", "held_by")?;
                d.set_item("agent", agent)?;
                d.set_item("expires_at", expires_at)?;
            }
        }
        Ok(d.into_any().unbind())
    }

    /// 13a (13.3): renew a claim from now. Returns `{"status": "held",
    /// "expires_at"}` or `{"status": "lost"}`.
    #[pyo3(signature = (topic, token, ttl=None))]
    fn renew(
        &mut self,
        py: Python<'_>,
        topic: String,
        token: String,
        ttl: Option<i64>,
    ) -> PyResult<PyObject> {
        let st = self.wr(move |db| db.renew(&topic, &token, ttl))?;
        claim_status(py, st)
    }

    /// 13a (13.3): release a claim: `{"status": "released"}` or `"lost"`.
    fn release(&mut self, py: Python<'_>, topic: String, token: String) -> PyResult<PyObject> {
        let st = self.wr(move |db| db.release(&topic, &token))?;
        claim_status(py, st)
    }

    /// 13a (13.3): whether `token` still holds `topic`: `{"status":
    /// "held", "expires_at"}` or `{"status": "lost"}`. Check before
    /// anything irreversible.
    fn check_claim(&mut self, py: Python<'_>, topic: String, token: String) -> PyResult<PyObject> {
        let st = self.rd(move |db| db.check_claim(&topic, &token))?;
        claim_status(py, st)
    }

    /// 13a (13.3): the live claims: dicts with `topic`, `holder`,
    /// `expires_at`, `lease`.
    fn claims(&mut self, py: Python<'_>) -> PyResult<Vec<PyObject>> {
        let cs = self.rd(|db| db.claims())?;
        cs.iter()
            .map(|c| {
                let d = PyDict::new_bound(py);
                d.set_item("topic", &c.topic)?;
                d.set_item("holder", &c.holder)?;
                d.set_item("expires_at", c.expires_at)?;
                d.set_item("lease", c.lease)?;
                Ok(d.into_any().unbind())
            })
            .collect()
    }

    /// 13a (13.3): record this handle's author as active (its presence
    /// record's `last_active`, at most once a minute). Returns whether it
    /// wrote.
    #[pyo3(signature = (role=None, tool=None))]
    fn touch_presence(&mut self, role: Option<String>, tool: Option<String>) -> PyResult<bool> {
        self.wr(move |db| db.touch_presence(role.as_deref(), tool.as_deref()))
    }

    /// 13a (13.3): the agents, most recently active first: dicts with
    /// `agent`, `role`, `tool`, `last_active`, `alive` (`True`, `False` or
    /// `None` for unknown) and `claims`.
    fn who(&mut self, py: Python<'_>) -> PyResult<Vec<PyObject>> {
        let ps = self.rd(|db| db.who())?;
        ps.iter()
            .map(|p| {
                let d = PyDict::new_bound(py);
                d.set_item("agent", &p.agent)?;
                d.set_item("role", p.role.clone())?;
                d.set_item("tool", p.tool.clone())?;
                d.set_item("last_active", p.last_active)?;
                d.set_item(
                    "alive",
                    match p.alive {
                        mnemo_core::Alive::Yes => Some(true),
                        mnemo_core::Alive::No => Some(false),
                        mnemo_core::Alive::Unknown => None,
                    },
                )?;
                d.set_item("claims", p.claims.clone())?;
                Ok(d.into_any().unbind())
            })
            .collect()
    }

    /// 13a: delete messages acked more than `days` days ago (default 30).
    /// Returns how many went.
    #[pyo3(signature = (days=30))]
    fn prune_messages(&mut self, days: u32) -> PyResult<usize> {
        self.wr(move |db| db.prune_messages(i64::from(days) * 86_400))
    }

    /// 13a: the agent the manifest names for a write that names none
    /// (`_mnemo.default_agent`), or `None`.
    fn default_agent(&mut self) -> PyResult<Option<String>> {
        self.rd(|db| db.default_agent())
    }

    /// 13a: set (or with `None`, clear) the manifest's default agent.
    /// Returns `"updated"` or `"unchanged"`.
    #[pyo3(signature = (agent))]
    fn set_default_agent(&mut self, agent: Option<String>) -> PyResult<&'static str> {
        let outcome = self.wr(move |db| db.set_default_agent(agent.as_deref()))?;
        Ok(write_outcome_str(outcome))
    }

    /// Summary statistics as a dict.
    fn stats(&mut self, py: Python<'_>) -> PyResult<PyObject> {
        let (s, snapshots) = self.rd(|db| Ok((db.stats()?, db.snapshots().len())))?;
        let d = PyDict::new_bound(py);
        d.set_item("memories", s.memories)?;
        d.set_item("deleted", s.deleted)?;
        d.set_item("dimensions", s.dimensions)?;
        d.set_item("file_bytes", s.file_bytes)?;
        d.set_item("agents", s.agents)?;
        d.set_item("encrypted", s.encrypted)?;
        d.set_item("created_at", s.created_at)?;
        d.set_item("wal_pages", s.wal_pages)?;
        // Phase 6 PR 11.0: how many sync_all calls the most recent
        // flush on this handle issued. `0` on a fresh handle before
        // any flush. Useful for diagnosing write-latency work.
        d.set_item("fsyncs_last_flush", s.fsyncs_last_flush)?;
        d.set_item("format_version", s.format_version)?;
        d.set_item("recall_mode", s.recall_mode.as_str())?;
        // TOK-1 (v0.15): "1", "2" or "mixed"; None on v8.
        d.set_item("keyword_tokenizer", s.keyword_tokenizer.map(|k| k.as_str()))?;
        d.set_item("snapshots", snapshots)?;
        // INSP-1 (RB-001.25): what's restorable now, not the policy.
        d.set_item("snapshots_retained", s.snapshots_retained)?;
        d.set_item("oldest_restorable_at", s.oldest_restorable_at)?;
        d.set_item("snapshot_pinned_bytes", s.snapshot_pinned_bytes)?;
        match s.index {
            Some(ix) => {
                let i = PyDict::new_bound(py);
                i.set_item("vectors", ix.vectors)?;
                i.set_item("partitions", ix.partitions)?;
                i.set_item("subspaces", ix.subspaces)?;
                d.set_item("index", i)?;
            }
            None => d.set_item("index", py.None())?,
        }
        Ok(d.into_any().unbind())
    }

    /// Flush any pending writes, then stream the (encrypted) file to
    /// `dest` atomically: writes a sibling temp file in `dest`'s
    /// parent directory, fsyncs it, renames onto `dest`, and fsyncs
    /// the parent directory on Unix. Refuses when `dest` resolves to
    /// the live database (would otherwise truncate the source).
    ///
    /// FIX-1 R-001.5 + R-002.2 part 3: delegates to the Rust core's
    /// `Mnemo::export_encrypted`, which uses the already-open file
    /// handle to copy bytes (so a Windows mandatory lock can't block
    /// the export) and compares `(dev, ino)` on Unix /
    /// canonicalized paths on Windows to catch symlinks + hard
    /// links + rename-onto-self. Pre-FIX-1 this was `close() +
    /// fs::copy()`, which left the handle unusable afterwards and
    /// happily truncated the database when `dest == path`.
    fn export_encrypted(&mut self, dest: &str) -> PyResult<()> {
        self.rd(|db| db.export_encrypted(dest))
    }

    /// Filesystem path of this database.
    #[getter]
    fn path(&self) -> &str {
        &self.path
    }

    // === Result cache (Phase 10.1 / 10.2 / 10.4) ==========================

    /// Insert or overwrite an exact-key cache entry.
    ///
    /// `value` accepts either `str` (UTF-8 encoded to bytes) or `bytes`.
    /// `content_type` defaults to `"text"`; use `"json"`, `"bytes"`, or
    /// any MIME string you want to round-trip on `cache_get`.
    #[pyo3(signature = (namespace, key, value, content_type="text", ttl_secs=None))]
    fn cache_put(
        &mut self,
        namespace: &str,
        key: &str,
        value: &Bound<'_, PyAny>,
        content_type: &str,
        ttl_secs: Option<u64>,
    ) -> PyResult<()> {
        let bytes = py_value_to_bytes(value)?;
        let opts = mnemo_core::CachePutOpts {
            content_type: content_type.to_string(),
            ttl_secs,
            cost_hint_ms: None,
        };
        self.wr(|db| db.cache_put(namespace, key, &bytes, opts))?;
        self.maybe_flush_after_cache_write()
    }

    /// Look up an exact-key cache entry. Returns `None` on miss or a
    /// dict with `{value, content_type, created_at, accessed_at,
    /// access_count, ttl_secs}` on hit. `value` is always returned as
    /// `bytes`; decode with `.decode('utf-8')` if you stored text.
    fn cache_get(&mut self, py: Python<'_>, namespace: &str, key: &str) -> PyResult<PyObject> {
        match self.rd(|db| db.cache_get(namespace, key))? {
            Some(hit) => {
                let d = PyDict::new_bound(py);
                d.set_item("value", pyo3::types::PyBytes::new_bound(py, &hit.value))?;
                d.set_item("content_type", hit.content_type)?;
                d.set_item("created_at", hit.created_at)?;
                d.set_item("accessed_at", hit.accessed_at)?;
                d.set_item("access_count", hit.access_count)?;
                if let Some(ttl) = hit.ttl_secs {
                    d.set_item("ttl_secs", ttl)?;
                }
                Ok(d.into())
            }
            None => Ok(py.None()),
        }
    }

    /// Tombstone a cache entry. Silently succeeds if the entry does
    /// not exist. Space reclaimed by `compact` (external CLI).
    fn cache_delete(&mut self, namespace: &str, key: &str) -> PyResult<()> {
        self.wr(|db| db.cache_delete(namespace, key))?;
        self.maybe_flush_after_cache_write()
    }

    /// Purge cache entries. `namespace=None` targets the whole cache.
    /// `expired_only=True` restricts to TTL-expired entries.
    /// Returns the count of newly tombstoned entries.
    #[pyo3(signature = (namespace=None, expired_only=false))]
    fn cache_purge(&mut self, namespace: Option<&str>, expired_only: bool) -> PyResult<usize> {
        let n = self.wr(|db| db.cache_purge(namespace, expired_only))?;
        self.maybe_flush_after_cache_write()?;
        Ok(n)
    }

    /// Select the cache flush policy for this handle.
    ///
    /// - `policy="strict"` (default at open): every cache mutation
    ///   through this binding calls `flush()` before returning, so
    ///   entries are always durable on return. Matches the historic
    ///   Python behavior.
    /// - `policy="batched"`: the engine buffers dirty cache entries
    ///   and auto-flushes when either `max_dirty` mutations have
    ///   accumulated OR `max_age_secs` has elapsed since the first
    ///   pending write. `cache_put` and friends stop calling `flush()`
    ///   themselves — the caller can drop the handle at any time and
    ///   any unflushed entries appear as **misses** on reopen, never
    ///   as corruption (guarded by the Phase 1.3 proptest).
    ///
    /// `max_dirty` and `max_age_secs` are ignored under `strict`;
    /// under `batched` they default to `64` and `5.0` respectively.
    #[pyo3(signature = (policy, max_dirty=None, max_age_secs=None))]
    fn set_cache_flush_policy(
        &mut self,
        policy: &str,
        max_dirty: Option<usize>,
        max_age_secs: Option<f64>,
    ) -> PyResult<()> {
        let (rust_policy, batched) = match policy {
            "strict" => (CacheFlushPolicy::Strict, false),
            "batched" => {
                let md = max_dirty.unwrap_or(64);
                let ma = std::time::Duration::from_secs_f64(max_age_secs.unwrap_or(5.0));
                (
                    CacheFlushPolicy::Batched {
                        max_dirty: md,
                        max_age: ma,
                    },
                    true,
                )
            }
            other => {
                return Err(PyValueError::new_err(format!(
                    "unknown cache flush policy '{other}' (expected 'strict' or 'batched')"
                )))
            }
        };
        self.rd(|db| {
            db.set_cache_flush_policy(rust_policy);
            Ok(())
        })?;
        self.batched_cache_flush = batched;
        Ok(())
    }

    /// Set the per-namespace eviction budget. On the next `cache_put`
    /// (or `cache_put_semantic`) into `namespace`, the LRU is evicted
    /// until both the live-entry count is at or below `max_entries`
    /// AND the live payload byte total is at or below `max_bytes`.
    ///
    /// Defaults at open (`max_entries = 10_000`, `max_bytes = 64 MiB`)
    /// are per-namespace; call this only when you need a tighter or
    /// looser cap for a specific namespace.
    fn set_cache_budget(
        &mut self,
        namespace: &str,
        max_entries: usize,
        max_bytes: u64,
    ) -> PyResult<()> {
        self.rd(|db| {
            db.set_cache_budget(
                namespace,
                CacheBudget {
                    max_entries,
                    max_bytes,
                },
            );
            Ok(())
        })
    }

    /// Cache statistics for `namespace` (or the whole cache if
    /// `None`). Returns a dict with `{entries, bytes, hits, misses,
    /// hit_rate, evictions}`.
    #[pyo3(signature = (namespace=None))]
    fn cache_stats(&mut self, py: Python<'_>, namespace: Option<&str>) -> PyResult<PyObject> {
        let s = self.rd(|db| Ok(db.cache_stats(namespace)))?;
        let d = PyDict::new_bound(py);
        d.set_item("entries", s.entries)?;
        d.set_item("bytes", s.bytes)?;
        d.set_item("hits", s.hits)?;
        d.set_item("misses", s.misses)?;
        d.set_item("hit_rate", s.hit_rate)?;
        d.set_item("evictions", s.evictions)?;
        Ok(d.into())
    }

    /// Insert or overwrite a semantic-cache entry (Phase 10.2).
    /// `vector` is a list of floats matching the database's
    /// dimensionality. `model` is matched exactly on lookup —
    /// different-model queries won't see this entry.
    // PyO3 bindings for functions with many kwargs naturally exceed the
    // clippy limit — the shape mirrors what a Python caller expects.
    // Restructuring into a builder would hurt the Python ergonomics
    // (`db.cache_put_semantic(...)` is the natural call site) without
    // any Rust-side benefit.
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (namespace, key, vector, value, model, content_type="text", ttl_secs=None))]
    fn cache_put_semantic(
        &mut self,
        namespace: &str,
        key: &str,
        vector: Vec<f32>,
        value: &Bound<'_, PyAny>,
        model: String,
        content_type: &str,
        ttl_secs: Option<u64>,
    ) -> PyResult<()> {
        let bytes = py_value_to_bytes(value)?;
        let opts = mnemo_core::SemanticCachePutOpts {
            content_type: content_type.to_string(),
            ttl_secs,
            cost_hint_ms: None,
            model,
        };
        self.wr(|db| db.cache_put_semantic(namespace, key, vector, &bytes, opts))?;
        self.maybe_flush_after_cache_write()
    }

    /// Semantic recall over the cache. Returns `None` on miss or a
    /// dict with `{value, similarity, content_type, ...}` on hit.
    /// `threshold` defaults to `0.97`.
    #[pyo3(signature = (namespace, query, model, threshold=0.97))]
    fn cache_get_semantic(
        &mut self,
        py: Python<'_>,
        namespace: &str,
        query: Vec<f32>,
        model: &str,
        threshold: f32,
    ) -> PyResult<PyObject> {
        // PY-1 (R-001.11): release the GIL — semantic cache lookup
        // scans the directory + cosines every candidate; O(entries)
        // and decrypts the body of the winner.
        let hit = self.rd_nogil(py, |db| {
            db.cache_get_semantic(namespace, &query, threshold, model)
        })?;
        match hit {
            Some((hit, similarity)) => {
                let d = PyDict::new_bound(py);
                d.set_item("value", pyo3::types::PyBytes::new_bound(py, &hit.value))?;
                d.set_item("similarity", similarity)?;
                d.set_item("content_type", hit.content_type)?;
                d.set_item("created_at", hit.created_at)?;
                d.set_item("accessed_at", hit.accessed_at)?;
                d.set_item("access_count", hit.access_count)?;
                if let Some(ttl) = hit.ttl_secs {
                    d.set_item("ttl_secs", ttl)?;
                }
                Ok(d.into())
            }
            None => Ok(py.None()),
        }
    }

    /// Text-side semantic cache lookup (Phase 3 PR 10a). Embeds
    /// `text` with the registered embedder and runs
    /// `cache_get_semantic(namespace, vector, model=embedder.name,
    /// threshold)`. Raises if no embedder is registered.
    ///
    /// Returns the same dict shape as `cache_get_semantic` on hit, or
    /// `None` on miss. The `model` component of the lookup is taken
    /// from the registered embedder's identity — so a semantic entry
    /// put under a different embedder won't match (consistent with
    /// the Rust-core semantic-cache contract).
    #[pyo3(signature = (namespace, text, threshold=0.97))]
    fn cache_get_semantic_text(
        slf: Py<Self>,
        py: Python<'_>,
        namespace: &str,
        text: &str,
        threshold: f32,
    ) -> PyResult<PyObject> {
        // PY-1 (R-001.11): take `slf: Py<Self>` so the Python-level
        // borrow drops before the embedder callback runs — same
        // pattern as `remember_text` / `recall_text`.
        let embedder = {
            let s = slf.borrow(py);
            s.embedder()?
        }; // PyRef drops here
        let identity = embedder.identity();
        let mut vs = embedder.embed(&[text]).map_err(to_py)?;
        let vector = vs.pop().ok_or_else(|| {
            PyRuntimeError::new_err("embedder returned no vector for the query text")
        })?;
        let model = identity.name;
        // PY-1 (R-001.11): release the GIL around the semantic scan,
        // same as `cache_get_semantic`.
        let mut s = slf.borrow_mut(py);
        let hit = s.rd_nogil(py, |db| {
            db.cache_get_semantic(namespace, &vector, threshold, &model)
        })?;
        drop(s);
        match hit {
            Some((hit, similarity)) => {
                let d = PyDict::new_bound(py);
                d.set_item("value", pyo3::types::PyBytes::new_bound(py, &hit.value))?;
                d.set_item("similarity", similarity)?;
                d.set_item("content_type", hit.content_type)?;
                d.set_item("created_at", hit.created_at)?;
                d.set_item("accessed_at", hit.accessed_at)?;
                d.set_item("access_count", hit.access_count)?;
                if let Some(ttl) = hit.ttl_secs {
                    d.set_item("ttl_secs", ttl)?;
                }
                Ok(d.into())
            }
            None => Ok(py.None()),
        }
    }

    // --- encrypted folder sync (v0.22.0) --------------------------------

    /// Initialize encrypted folder sync on this brain.
    ///
    /// Returns a secret-free dict (`state` + `markerless_tombstones_added`);
    /// never exposes `group_key`.
    #[pyo3(signature = (*, label = None, dir = None, allow_git_repo = false))]
    fn sync_init(
        &mut self,
        py: Python<'_>,
        label: Option<String>,
        dir: Option<std::path::PathBuf>,
        allow_git_repo: bool,
    ) -> PyResult<PyObject> {
        let opts = mnemo_core::SyncInitOptions {
            device_label: label,
            default_dir: dir,
            allow_git_repo,
        };
        let report = self.wr(|db| db.sync_init(&opts))?;
        let val =
            serde_json::to_value(&report).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        json_to_py(py, &val)
    }

    /// Write a checked, ready-to-transfer replica clone at `out_path`.
    #[pyo3(signature = (out_path, *, label = None))]
    fn sync_clone(
        &mut self,
        py: Python<'_>,
        out_path: std::path::PathBuf,
        label: Option<String>,
    ) -> PyResult<PyObject> {
        let opts = mnemo_core::SyncCloneOptions {
            device_label: label,
        };
        let report = self.wr(|db| db.sync_clone(&out_path, &opts))?;
        let val =
            serde_json::to_value(&report).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        json_to_py(py, &val)
    }

    /// Mint a fresh replica identity for a copied brain.
    #[pyo3(signature = (*, label = None))]
    fn sync_new_replica(&mut self, py: Python<'_>, label: Option<String>) -> PyResult<PyObject> {
        let opts = mnemo_core::SyncNewReplicaOptions {
            device_label: label,
        };
        let report = self.wr(|db| db.sync_new_replica(&opts))?;
        let val =
            serde_json::to_value(&report).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        json_to_py(py, &val)
    }

    /// Rebind this replica's path+host origin hash after moving or renaming the file.
    fn sync_rebind(&mut self, py: Python<'_>) -> PyResult<PyObject> {
        let report = self.wr(|db| db.sync_rebind())?;
        let val =
            serde_json::to_value(&report).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        json_to_py(py, &val)
    }

    /// Set or clear (`dir=None`) the local-only sticky sync directory.
    #[pyo3(signature = (dir = None, *, allow_git_repo = false))]
    fn sync_set_dir(
        &mut self,
        dir: Option<std::path::PathBuf>,
        allow_git_repo: bool,
    ) -> PyResult<Option<String>> {
        let saved = self.wr(|db| db.sync_set_dir(dir.as_deref(), allow_git_repo))?;
        Ok(saved.map(|p| p.display().to_string()))
    }

    /// Return secret-free sync status (`None` if sync has not been initialized).
    ///
    /// Strictly read-only; never exposes `group_key`.
    #[pyo3(signature = (dir = None, *, allow_git_repo = false))]
    fn sync_status(
        &mut self,
        py: Python<'_>,
        dir: Option<std::path::PathBuf>,
        allow_git_repo: bool,
    ) -> PyResult<PyObject> {
        let status = self.rd(|db| db.sync_status(dir.as_deref(), allow_git_repo))?;
        match status {
            None => Ok(py.None()),
            Some(st) => {
                let val = serde_json::to_value(&st)
                    .map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
                json_to_py(py, &val)
            }
        }
    }

    /// Export unexported local changes as chunked encrypted `MNSYNC1` envelopes.
    ///
    /// `since` may be `"auto"` (default), `"all"`, or a `dict[str, int]` version vector.
    #[pyo3(signature = (dir = None, *, since = None, allow_git_repo = false, max_chunk_bytes = None))]
    fn sync_export(
        &mut self,
        py: Python<'_>,
        dir: Option<std::path::PathBuf>,
        since: Option<&Bound<'_, PyAny>>,
        allow_git_repo: bool,
        max_chunk_bytes: Option<usize>,
    ) -> PyResult<PyObject> {
        let since_mode = match since {
            None => mnemo_core::SyncSince::Auto,
            Some(obj) => {
                if let Ok(s) = obj.extract::<String>() {
                    match s.as_str() {
                        "auto" => mnemo_core::SyncSince::Auto,
                        "all" => mnemo_core::SyncSince::All,
                        _ => {
                            return Err(PyValueError::new_err(format!(
                                "unknown since '{s}' (expected 'auto', 'all', or dict[str, int])"
                            )));
                        }
                    }
                } else if let Ok(map) = obj.extract::<std::collections::BTreeMap<String, u64>>() {
                    mnemo_core::SyncSince::Vector(map)
                } else {
                    return Err(PyTypeError::new_err(
                        "since must be 'auto', 'all', or dict[str, int]",
                    ));
                }
            }
        };
        let opts = mnemo_core::SyncExportOptions {
            since: since_mode,
            allow_git_repo,
            max_chunk_bytes,
        };
        let report = self.wr(|db| db.sync_export(dir.as_deref(), &opts))?;
        let val =
            serde_json::to_value(&report).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        json_to_py(py, &val)
    }

    /// Incrementally import encrypted peer envelopes into this brain in place.
    #[pyo3(signature = (path_or_dir = None, *, allow_git_repo = false))]
    fn sync_import(
        &mut self,
        py: Python<'_>,
        path_or_dir: Option<std::path::PathBuf>,
        allow_git_repo: bool,
    ) -> PyResult<PyObject> {
        let opts = mnemo_core::SyncImportOptions {
            allow_git_repo,
            now_ms: None,
        };
        let report = self.wr(|db| db.sync_import(path_or_dir.as_deref(), &opts))?;
        let val =
            serde_json::to_value(&report).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        json_to_py(py, &val)
    }

    /// Plan an import strictly read-only without mutating the brain or burning `wal_seq`.
    #[pyo3(signature = (path_or_dir = None, *, allow_git_repo = false))]
    fn sync_import_dry_run(
        &mut self,
        py: Python<'_>,
        path_or_dir: Option<std::path::PathBuf>,
        allow_git_repo: bool,
    ) -> PyResult<PyObject> {
        let opts = mnemo_core::SyncImportOptions {
            allow_git_repo,
            now_ms: None,
        };
        let report = self.rd(|db| db.sync_import_dry_run(path_or_dir.as_deref(), &opts))?;
        let val =
            serde_json::to_value(&report).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        json_to_py(py, &val)
    }

    /// Export local changes then import peer envelopes in one call.
    #[pyo3(signature = (dir = None, *, allow_git_repo = false, max_chunk_bytes = None))]
    fn sync_folder(
        &mut self,
        py: Python<'_>,
        dir: Option<std::path::PathBuf>,
        allow_git_repo: bool,
        max_chunk_bytes: Option<usize>,
    ) -> PyResult<PyObject> {
        let opts = mnemo_core::SyncFolderOptions {
            export: mnemo_core::SyncExportOptions {
                since: mnemo_core::SyncSince::Auto,
                allow_git_repo,
                max_chunk_bytes,
            },
            import: mnemo_core::SyncImportOptions {
                allow_git_repo,
                now_ms: None,
            },
        };
        let report = self.wr(|db| db.sync_folder(dir.as_deref(), &opts))?;
        let val =
            serde_json::to_value(&report).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        json_to_py(py, &val)
    }

    /// Begin a conversation `Session` for `agent_id`.
    ///
    /// The session records turns as working memory and, when closed,
    /// consolidates them into episodic memory.
    fn session(slf: Bound<'_, Self>, agent_id: String) -> Session {
        Session {
            db: slf.unbind(),
            agent_id,
            session_id: Ulid::new().to_string(),
            turns: Vec::new(),
            open: true,
        }
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __exit__(
        &mut self,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        // PY-1: delegate to `close()` (not the core's `close` directly)
        // so the OS file lock actually releases on `with` exit. Pre-PY-1
        // this called `Core::close` on the still-held `Core`, which
        // flushed but left the exclusive lock in place until Python GC
        // collected the Mnemo object — so a `with mnemo.open(...) as
        // db:` block immediately followed by `mnemo.open(same_path)` in
        // the same process raised `Locked`. `close()` is idempotent and
        // no-ops on a read-only handle (keeping the v0.4.0-era fix that
        // read-only `with` blocks don't raise `ReadOnly` on scope exit).
        self.close()?;
        Ok(false) // do not suppress exceptions
    }

    /// `repr` on a closed handle should still succeed — it's often
    /// called by Python error handlers — so we fall back to the
    /// post-close shape instead of propagating the `database is
    /// closed` error through `__repr__`.
    fn __repr__(&self) -> String {
        match self.inner.as_ref() {
            Some(Handle::Plain(core)) => {
                format!("<mnemo.Mnemo path='{}' memories={}>", self.path, core.len())
            }
            // No window just for a repr.
            Some(Handle::Shared(_)) => format!("<mnemo.Mnemo path='{}' shared>", self.path),
            None => format!("<mnemo.Mnemo path='{}' closed>", self.path),
        }
    }
}

// --- conversation sessions ----------------------------------------------

/// Validate a role string, raising `ValueError` on an unknown value.
fn check_role(s: &str) -> PyResult<String> {
    match s {
        "user" | "assistant" | "system" => Ok(s.to_string()),
        _ => Err(PyValueError::new_err(format!(
            "unknown role '{s}' (expected user, assistant, or system)"
        ))),
    }
}

/// One conversation turn, recorded into working memory by `Session.add_turn`.
///
/// The `vector` is the caller-supplied embedding of `content`; Mnemo does not
/// embed text itself.
#[pyclass]
#[derive(Clone)]
struct Turn {
    role: String,
    content: String,
    vector: Vec<f32>,
}

#[pymethods]
impl Turn {
    /// A turn with an explicit role (`"user"`, `"assistant"`, or `"system"`).
    #[new]
    fn new(role: &str, content: String, vector: Vec<f32>) -> PyResult<Self> {
        Ok(Turn {
            role: check_role(role)?,
            content,
            vector,
        })
    }

    /// Shorthand for a user turn.
    #[staticmethod]
    fn user(content: String, vector: Vec<f32>) -> Turn {
        Turn {
            role: "user".into(),
            content,
            vector,
        }
    }

    /// Shorthand for an assistant turn.
    #[staticmethod]
    fn assistant(content: String, vector: Vec<f32>) -> Turn {
        Turn {
            role: "assistant".into(),
            content,
            vector,
        }
    }

    /// Shorthand for a system turn.
    #[staticmethod]
    fn system(content: String, vector: Vec<f32>) -> Turn {
        Turn {
            role: "system".into(),
            content,
            vector,
        }
    }

    #[getter]
    fn role(&self) -> &str {
        &self.role
    }
    #[getter]
    fn content(&self) -> &str {
        &self.content
    }
    #[getter]
    fn vector(&self) -> Vec<f32> {
        self.vector.clone()
    }

    fn __repr__(&self) -> String {
        format!(
            "<mnemo.Turn role='{}' content='{}'>",
            self.role, self.content
        )
    }
}

/// A scoped conversation session over a [`Mnemo`] database.
///
/// Created by `Mnemo.session(agent_id)`. Holds a handle to the database,
/// records turns as `working` memory tagged with this session, and on `close`
/// **consolidates** them into durable `episodic` memory. Mirrors the Rust
/// core's `Session` type; because Python cannot hold the core's borrowing
/// `Session<'db>` directly, this re-borrows the database on each call.
#[pyclass]
struct Session {
    db: Py<Mnemo>,
    agent_id: String,
    session_id: String,
    turns: Vec<String>,
    open: bool,
}

impl Session {
    /// Error if the session has already been closed or discarded.
    fn ensure_open(&self) -> PyResult<()> {
        if self.open {
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("session is already closed"))
        }
    }
}

#[pymethods]
impl Session {
    /// This session's unique id (a ULID string), stamped on every turn.
    fn id(&self) -> &str {
        &self.session_id
    }

    /// The agent this session belongs to.
    fn agent(&self) -> &str {
        &self.agent_id
    }

    /// Ids of the turns recorded so far, in order.
    fn turn_ids(&self) -> Vec<String> {
        self.turns.clone()
    }

    /// How many turns have been recorded.
    fn turn_count(&self) -> usize {
        self.turns.len()
    }

    /// Record a conversation turn as a `working` memory tagged with this
    /// session and agent. Writes are staged until `close` (or any flush).
    fn add_turn(&mut self, py: Python<'_>, turn: &Turn) -> PyResult<String> {
        self.ensure_open()?;
        let memory = Memory::new(
            turn.content.clone(),
            MemoryType::Working,
            turn.vector.clone(),
        )
        .with_agent(&self.agent_id)
        .with_session(&self.session_id)
        .with_meta("role", serde_json::Value::String(turn.role.clone()));

        let mut db = self.db.borrow_mut(py);
        let id = db.wr(|core| core.remember(memory))?;
        self.turns.push(id.to_string());
        Ok(id.to_string())
    }

    /// Retrieve memories for context injection, scoped to this session's
    /// agent. Any `agent_id` argument is ignored — a session always recalls
    /// within its own agent's view (its private memories plus shared ones).
    #[pyo3(signature = (query, top_k=10, memory_types=None))]
    fn recall(
        &mut self,
        py: Python<'_>,
        query: Vec<f32>,
        top_k: usize,
        memory_types: Option<Vec<String>>,
    ) -> PyResult<Vec<PyObject>> {
        self.ensure_open()?;
        let mut req = RecallRequest::new(query).top_k(top_k).agent(&self.agent_id);
        if let Some(types) = memory_types {
            let parsed: PyResult<Vec<MemoryType>> = types.iter().map(|t| parse_type(t)).collect();
            req = req.types(parsed?);
        }
        let mut db = self.db.borrow_mut(py);
        let hits = db.rd(|core| core.recall(&req))?;
        let mut out = Vec::with_capacity(hits.len());
        for h in hits {
            let dict = memory_to_dict(py, &h.memory)?;
            let bound = dict.bind(py);
            bound.set_item("score", h.score)?;
            bound.set_item("similarity", h.similarity)?;
            out.push(dict);
        }
        Ok(out)
    }

    /// End the session, **consolidating** its turns into episodic memory:
    /// each turn still typed `working` is promoted to `episodic`. Returns the
    /// number promoted; the database is flushed before returning.
    fn close(&mut self, py: Python<'_>) -> PyResult<usize> {
        self.ensure_open()?;
        let ids = self
            .turns
            .iter()
            .map(|t| parse_id(t))
            .collect::<PyResult<Vec<_>>>()?;
        let mut db = self.db.borrow_mut(py);
        // One write window for the whole consolidation (12.4: one call,
        // one window); a plain handle flushes at the end, as before.
        let promoted = db.wr(|core| {
            let mut promoted = 0;
            for id in &ids {
                // A turn could have been deleted elsewhere — skip if it is gone.
                let mut memory = match core.get(id) {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                if memory.memory_type == MemoryType::Working {
                    memory.memory_type = MemoryType::Episodic;
                    core.remember(memory)?;
                    promoted += 1;
                }
            }
            core.flush()?;
            Ok(promoted)
        })?;
        self.open = false;
        Ok(promoted)
    }

    /// End the session, **discarding** its turns instead of consolidating —
    /// every turn this session recorded is deleted. Returns the number
    /// removed; the database is flushed before returning.
    fn discard(&mut self, py: Python<'_>) -> PyResult<usize> {
        self.ensure_open()?;
        let ids = self
            .turns
            .iter()
            .map(|t| parse_id(t))
            .collect::<PyResult<Vec<_>>>()?;
        let mut db = self.db.borrow_mut(py);
        let removed = db.wr(|core| {
            let mut removed = 0;
            for id in &ids {
                if core.delete(id).is_ok() {
                    removed += 1;
                }
            }
            core.flush()?;
            Ok(removed)
        })?;
        self.open = false;
        Ok(removed)
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    /// Exiting the `with` block consolidates the session (like `close`),
    /// unless it was already closed or discarded.
    fn __exit__(
        &mut self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        if self.open {
            self.close(py)?;
        }
        Ok(false) // do not suppress exceptions
    }

    fn __repr__(&self) -> String {
        format!(
            "<mnemo.Session id='{}' agent='{}' turns={} open={}>",
            self.session_id,
            self.agent_id,
            self.turns.len(),
            self.open
        )
    }
}

// --- module-level entry point -------------------------------------------

/// Open an existing database, or create one if `path` does not yet exist.
///
/// `dimensions` is required only when creating; it is ignored for an existing
/// file (the stored dimensionality wins).
///
/// `passphrase=None` (12.3, v0.15) opens an existing file through the
/// key-source chain, picked by the file's kind: `MNEMO_KEY`,
/// `MNEMO_KEY_FILE`, `MNEMO_KEY_COMMAND` or the OS keychain for a key;
/// `MNEMO_PASSPHRASE` or the keychain for a passphrase. It never prompts, and
/// raises `ValueError` for a missing file (create one with `mnemo init`) or
/// when no source has a secret. Works with `read_only` and `shared`.
///
/// `read_only=True` opens the file with a shared OS lock and blocks every
/// mutating call (raises `RuntimeError: operation requires a read-write
/// handle`). Read-only opens are refused if the file has a pending WAL
/// recovery or a pending format-version migration — open read-write once
/// to clear either, then reopen read-only. Cannot be combined with
/// creation: read-only + non-existent path raises `ValueError`.
///
/// `shared=True` opens the file in **shared mode** (12.4): several
/// processes, sessions and tools can use it at once. The handle takes the
/// file's lock for each call and holds nothing between calls; every method
/// is one read or one write, and each write commits before it returns.
/// `wait` is how long one call may wait for the lock, in seconds, before
/// `LockedError`. The file must exist (create it with a plain `open`
/// first) and can't be combined with `read_only`. It's refused on a network
/// or synced folder unless `allow_network_fs=True`. A shared handle keeps
/// its passphrase in memory for its whole life (zeroized at close), so it
/// can follow a compaction. Explicit file-wide settings raise
/// `UnsupportedError`. What the handle warns about once is raised as a
/// `UserWarning` at open and kept in `notices()`. `cancel` (a
/// `CancelToken`) lets another thread cancel a call that is waiting for
/// the lock.
#[pyfunction]
#[pyo3(signature = (path, passphrase=None, dimensions=None, read_only=false, *,
                    shared=false, wait=10.0, allow_network_fs=false, cancel=None,
                    allow_env=true))]
#[allow(clippy::too_many_arguments)]
fn open(
    py: Python<'_>,
    path: &str,
    passphrase: Option<&str>,
    dimensions: Option<usize>,
    read_only: bool,
    shared: bool,
    wait: f64,
    allow_network_fs: bool,
    cancel: Option<CancelToken>,
    allow_env: bool,
) -> PyResult<Mnemo> {
    // 12.3 step 2: no passphrase means the key-source chain (or keychain-only when allow_env=False).
    let Some(passphrase) = passphrase else {
        return open_through_chain(
            py,
            path,
            read_only,
            shared,
            wait,
            allow_network_fs,
            cancel,
            allow_env,
        );
    };
    if shared {
        let opts = shared_options(read_only, wait, allow_network_fs, cancel)?;
        let (path_s, pp_s) = (path.to_string(), passphrase.to_string());
        let s = py
            .allow_threads(move || Core::open_shared(&path_s, &pp_s, opts))
            .map_err(to_py)?;
        return shared_handle(py, path, s);
    }
    let exists = std::path::Path::new(path).exists();
    // PY-1 (R-001.11): release the GIL around the Argon2id KDF call
    // that `Core::open` / `Core::create` runs through its KEK
    // derivation. On default `KdfParams::secure` params the KDF is
    // ~50–100 ms; pre-PY-1 that stalled every other Python thread.
    let path_s = path.to_string();
    let pp_s = passphrase.to_string();
    let inner = py.allow_threads(move || -> mnemo_core::Result<Core> {
        if read_only {
            if !exists {
                return Err(mnemo_core::MnemoError::Invalid(
                    "read_only=True cannot create a new database".into(),
                ));
            }
            Core::open_read_only(&path_s, &pp_s)
        } else if exists {
            Core::open(&path_s, &pp_s)
        } else {
            let dims = dimensions.ok_or_else(|| {
                mnemo_core::MnemoError::Invalid(
                    "dimensions is required when creating a new database".into(),
                )
            })?;
            let cfg = MnemoConfig {
                dimensions: dims,
                ..Default::default()
            };
            Core::create(&path_s, &pp_s, cfg)
        }
    });
    let inner = match inner {
        Ok(c) => c,
        Err(mnemo_core::MnemoError::Invalid(msg)) if msg.contains("read_only=True cannot") => {
            return Err(PyValueError::new_err(msg));
        }
        Err(mnemo_core::MnemoError::Invalid(msg)) if msg.contains("dimensions is required") => {
            return Err(PyValueError::new_err(msg));
        }
        Err(e) => return Err(to_py(e)),
    };
    // 12.3 (the keys note, section 1, rule 7): a passphrase on raw-key KDF
    // parameters is said once, as for a shared handle's notices.
    for n in inner.notices() {
        if let Err(e) = PyErr::warn_bound(
            py,
            &py.get_type_bound::<pyo3::exceptions::PyUserWarning>(),
            &format!("mnemo: {n}"),
            1,
        ) {
            e.write_unraisable_bound(py, None);
        }
    }
    let mut inner = inner;
    inner.set_workspace_root(mnemo_core::detect_workspace_root_from_cwd());
    Ok(Mnemo {
        inner: Some(Handle::Plain(inner)),
        path: path.to_string(),
        batched_cache_flush: false,
    })
}

/// Raise `msg` as a `UserWarning` (where warnings are errors, it goes to
/// `sys.unraisablehook` and the call goes on).
fn warn_user(py: Python<'_>, msg: &str) {
    if let Err(e) = PyErr::warn_bound(
        py,
        &py.get_type_bound::<pyo3::exceptions::PyUserWarning>(),
        msg,
        1,
    ) {
        e.write_unraisable_bound(py, None);
    }
}

/// 12.3 step 2: `open(path)` with no passphrase. The secret comes from the
/// key-source chain, by the file's kind (`MNEMO_KEY`, `MNEMO_KEY_FILE`,
/// `MNEMO_KEY_COMMAND` or the keychain for a key; `MNEMO_PASSPHRASE` or the
/// keychain for a passphrase), never a prompt. The file must exist:
/// creating with a generated key is `mnemo init`'s, where the recovery code
/// can be shown safely.
#[allow(clippy::too_many_arguments)]
fn open_through_chain(
    py: Python<'_>,
    path: &str,
    read_only: bool,
    shared: bool,
    wait: f64,
    allow_network_fs: bool,
    cancel: Option<CancelToken>,
    allow_env: bool,
) -> PyResult<Mnemo> {
    use mnemo_core::keys::{self, Resolution, Secret};
    if !std::path::Path::new(path).exists() {
        return Err(PyValueError::new_err(format!(
            "{path} doesn't exist: create it with `mnemo init {path}` (a generated key, kept in \
             the keychain), or pass a passphrase to create it here"
        )));
    }
    let store = keys::default_store();
    let resolved = if allow_env {
        keys::resolve(path, store.as_deref(), keys::CLI_COMMAND_TIMEOUT)
    } else {
        keys::resolve_keychain_only(path, store.as_deref())
    }
    .map_err(to_py)?;
    let found = match resolved {
        Resolution::Found(f) => f,
        Resolution::NoSource { .. } => {
            if !allow_env {
                return Err(PyValueError::new_err(format!(
                    "no keychain secret for {path} (allow_env=False: process environment \
                     variables were not consulted; pass a passphrase or key, or unlock the brain \
                     in the keychain)"
                )));
            }
            return Err(PyValueError::new_err(format!(
                "no secret for {path}: pass a passphrase, set MNEMO_PASSPHRASE, MNEMO_KEY, \
                 MNEMO_KEY_FILE or MNEMO_KEY_COMMAND, or keep its key in the keychain \
                 (`mnemo init`, `mnemo unlock`)"
            )));
        }
    };
    for n in &found.notes {
        warn_user(py, &format!("mnemo: {n}"));
    }
    let secret = found.secret;
    if shared {
        let opts = shared_options(read_only, wait, allow_network_fs, cancel)?;
        let path_s = path.to_string();
        let s = py
            .allow_threads(move || match &secret {
                Secret::Passphrase(p) => Core::open_shared(&path_s, p, opts),
                Secret::Key(k) => Core::open_shared_with_key(&path_s, k, opts),
            })
            .map_err(to_py)?;
        return shared_handle(py, path, s);
    }
    let path_s = path.to_string();
    let inner = py
        .allow_threads(move || match (&secret, read_only) {
            (Secret::Passphrase(p), false) => Core::open(&path_s, p),
            (Secret::Passphrase(p), true) => Core::open_read_only(&path_s, p),
            (Secret::Key(k), false) => Core::open_with_key(&path_s, k),
            (Secret::Key(k), true) => Core::open_read_only_with_key(&path_s, k),
        })
        .map_err(to_py)?;
    for n in inner.notices() {
        warn_user(py, &format!("mnemo: {n}"));
    }
    let mut inner = inner;
    inner.set_workspace_root(mnemo_core::detect_workspace_root_from_cwd());
    Ok(Mnemo {
        inner: Some(Handle::Plain(inner)),
        path: path.to_string(),
        batched_cache_flush: false,
    })
}

/// `SharedOptions` from `open`'s arguments, or `ValueError`.
fn shared_options(
    read_only: bool,
    wait: f64,
    allow_network_fs: bool,
    cancel: Option<CancelToken>,
) -> PyResult<SharedOptions> {
    if read_only {
        return Err(PyValueError::new_err(
            "shared=True can't be combined with read_only=True (a shared handle reads under \
             the shared lock and writes under the exclusive one, call by call)",
        ));
    }
    if !wait.is_finite() || wait < 0.0 {
        return Err(PyValueError::new_err(format!(
            "wait must be a number of seconds, 0 or more (got {wait})"
        )));
    }
    let mut opts = SharedOptions::default();
    opts.deadline = std::time::Duration::from_secs_f64(wait.min(1e9));
    opts.allow_network_fs = allow_network_fs;
    opts.cancel = cancel.map(|t| t.inner);
    Ok(opts)
}

/// Wrap a shared handle, raising each of its notices once as a
/// `UserWarning` (where warnings are errors, the warning goes to
/// `sys.unraisablehook` and the open still succeeds).
fn shared_handle(py: Python<'_>, path: &str, s: SharedMnemo) -> PyResult<Mnemo> {
    for n in s.notices() {
        if let Err(e) = PyErr::warn_bound(
            py,
            &py.get_type_bound::<pyo3::exceptions::PyUserWarning>(),
            &format!("mnemo shared mode: {n}"),
            1,
        ) {
            e.write_unraisable_bound(py, None);
        }
    }
    let mut s = s;
    s.set_workspace_root(mnemo_core::detect_workspace_root_from_cwd());
    Ok(Mnemo {
        inner: Some(Handle::Shared(s)),
        path: path.to_string(),
        batched_cache_flush: false,
    })
}

/// A 32-byte key from `bytes`, or `ValueError`.
fn key_from_bytes(key: &[u8]) -> PyResult<[u8; 32]> {
    key.try_into().map_err(|_| {
        PyValueError::new_err(format!("key must be exactly 32 bytes, got {}", key.len()))
    })
}

/// Open (or, with `dimensions`, create) a database unlocked by a raw
/// 256-bit key instead of a passphrase (PERF-1 step 7). `key` is 32
/// uniformly random bytes, typically from `generate_key()` and stored in an
/// OS keychain; it gets no stretching, so opening skips the Argon2id cost.
/// Files created this way open only with their key (and `rekey` switches
/// back to a passphrase).
///
/// `shared`, `wait` and `allow_network_fs` work as in `open`.
#[pyfunction]
#[pyo3(signature = (path, key, dimensions=None, read_only=false, *,
                    shared=false, wait=10.0, allow_network_fs=false, cancel=None))]
#[allow(clippy::too_many_arguments)]
fn open_with_key(
    py: Python<'_>,
    path: &str,
    key: &[u8],
    dimensions: Option<usize>,
    read_only: bool,
    shared: bool,
    wait: f64,
    allow_network_fs: bool,
    cancel: Option<CancelToken>,
) -> PyResult<Mnemo> {
    let key = key_from_bytes(key)?;
    if shared {
        let opts = shared_options(read_only, wait, allow_network_fs, cancel)?;
        let path_s = path.to_string();
        let s = py
            .allow_threads(move || Core::open_shared_with_key(&path_s, &key, opts))
            .map_err(to_py)?;
        return shared_handle(py, path, s);
    }
    let exists = std::path::Path::new(path).exists();
    if read_only && !exists {
        return Err(PyValueError::new_err(
            "read_only=True cannot create a new database",
        ));
    }
    if !exists && dimensions.is_none() {
        return Err(PyValueError::new_err(
            "dimensions is required when creating a new database",
        ));
    }
    let path_s = path.to_string();
    let inner = py
        .allow_threads(move || -> mnemo_core::Result<Core> {
            if read_only {
                Core::open_read_only_with_key(&path_s, &key)
            } else if exists {
                Core::open_with_key(&path_s, &key)
            } else {
                let cfg = MnemoConfig {
                    dimensions: dimensions.unwrap_or(0),
                    ..Default::default()
                };
                Core::create_with_key(&path_s, &key, cfg)
            }
        })
        .map_err(to_py)?;
    let mut inner = inner;
    inner.set_workspace_root(mnemo_core::detect_workspace_root_from_cwd());
    Ok(Mnemo {
        inner: Some(Handle::Plain(inner)),
        path: path.to_string(),
        batched_cache_flush: false,
    })
}

/// 32 random bytes for `open_with_key` (from the OS-seeded CSPRNG). Keep it
/// in a keychain: the file can't be opened without it.
#[pyfunction]
fn generate_key(py: Python<'_>) -> PyObject {
    pyo3::types::PyBytes::new_bound(py, &Core::generate_key())
        .into_any()
        .unbind()
}

/// Header-only read-only verification (`RB-037.1`): returns `True` if raw
/// 32-byte `key` decrypts the `.mnemo` header at `path`, `False` if the key
/// does not match, and raises on I/O errors or non-`.mnemo`/tampered files.
/// Takes no locks, creates no `.mnemo-shared` sidecar, and skips catalog load.
#[pyfunction]
fn key_opens(py: Python<'_>, path: &str, key: &[u8]) -> PyResult<bool> {
    let key = key_from_bytes(key)?;
    let path_s = path.to_string();
    py.allow_threads(move || Core::key_opens(&path_s, &key))
        .map_err(to_py)
}

/// 12.3 step 5 (v0.15): fetch the built-in embedder's model (91.0 MB) into
/// the cache directory, checking each file's SHA-256, and return the
/// directory. Nothing is fetched when it's there already. The size and the
/// place are said on stderr before a download. Raises `RuntimeError` when
/// the download fails or this build has no built-in embedder.
#[pyfunction]
fn install_builtin_embedder(py: Python<'_>) -> PyResult<String> {
    #[cfg(feature = "embed-candle")]
    {
        let dir = py
            .allow_threads(|| {
                let dir = mnemo_core::builtin::install(&mut |m| eprintln!("{m}"))?;
                mnemo_core::BuiltinEmbedder::load().map(|_| dir)
            })
            .map_err(to_py)?;
        Ok(dir.display().to_string())
    }
    #[cfg(not(feature = "embed-candle"))]
    {
        let _ = py;
        Err(PyRuntimeError::new_err(
            "this build of mnemo_engine has no built-in embedder",
        ))
    }
}

/// 12.3 step 5 (v0.15): the built-in embedder, as a dict: `available`
/// (whether this build has it) and, when it does, `model`, `revision`,
/// `identity` (the name a file records), `dimensions`, `cache_dir`,
/// `installed` and `download_bytes`.
#[pyfunction]
fn builtin_embedder_info(py: Python<'_>) -> PyResult<PyObject> {
    let d = PyDict::new_bound(py);
    #[cfg(feature = "embed-candle")]
    {
        use mnemo_core::builtin;
        d.set_item("available", true)?;
        d.set_item("model", builtin::MODEL)?;
        d.set_item("revision", builtin::REVISION)?;
        d.set_item("identity", builtin::identity().name)?;
        d.set_item("dimensions", builtin::DIMENSIONS)?;
        d.set_item(
            "cache_dir",
            builtin::model_dir().map_err(to_py)?.display().to_string(),
        )?;
        d.set_item("installed", builtin::is_installed())?;
        d.set_item("download_bytes", builtin::download_size())?;
    }
    #[cfg(not(feature = "embed-candle"))]
    d.set_item("available", false)?;
    Ok(d.into())
}

/// Rewrite the file at `path` out-of-place, dropping tombstoned and
/// expired memories and reclaiming stale pages. The compacted file
/// atomically replaces the original via `rename`.
///
/// Callers must not have `path` open elsewhere — this function opens
/// it exclusively for reads and takes the file lock for writes.
///
/// Returns a dict `{before, after}` with the live-memory counts on
/// either side of the rewrite. `before - after` is how many
/// tombstones + expired entries were dropped.
#[pyfunction]
#[pyo3(signature = (path, passphrase, *, drop_turn_vectors=false))]
fn compact_file(
    py: Python<'_>,
    path: &str,
    passphrase: &str,
    drop_turn_vectors: bool,
) -> PyResult<PyObject> {
    // PY-1 (R-001.11): release the GIL — compaction opens the source
    // (Argon2 KDF), creates the target (second Argon2), copies every
    // live memory + cache entry (FIX-1 R-001.1: now including the
    // cache), rebuilds the ANN index, flushes, renames. Multi-second
    // on realistic corpora.
    let path = path.to_string();
    let pp = passphrase.to_string();
    let opts = mnemo_core::CompactOptions::default().drop_turn_vectors(drop_turn_vectors);
    let report = py
        .allow_threads(move || Core::compact_file_with_options(&path, &pp, opts))
        .map_err(to_py)?;
    compact_report_dict(py, report)
}

/// A `CompactReport` as the dict `compact_file` and `compact_file_with_key`
/// return.
fn compact_report_dict(py: Python<'_>, report: mnemo_core::CompactReport) -> PyResult<PyObject> {
    let d = PyDict::new_bound(py);
    d.set_item("before", report.before)?;
    d.set_item("after", report.after)?;
    // PY-1 + FIX-1 R-001.1: report cache counts too.
    d.set_item("cache_before", report.cache_before)?;
    d.set_item("cache_after", report.cache_after)?;
    d.set_item("zero_vector_manifests", report.zero_vector_manifests)?;
    d.set_item("zero_vector_memories", report.zero_vector_memories)?;
    d.set_item("folded_marker_turns", report.folded_marker_turns)?;
    d.set_item("dropped_turn_vectors", report.dropped_turn_vectors)?;
    Ok(d.into_any().unbind())
}

/// RB-003.6 (v0.13.1): `compact_file` for a raw-key file (32 bytes): the
/// same rewrite, under the same key. Converts a v8 file to v9.
#[pyfunction]
#[pyo3(signature = (path, key, *, drop_turn_vectors=false))]
fn compact_file_with_key(
    py: Python<'_>,
    path: &str,
    key: &[u8],
    drop_turn_vectors: bool,
) -> PyResult<PyObject> {
    let key = key_from_bytes(key)?;
    let path = path.to_string();
    let opts = mnemo_core::CompactOptions::default().drop_turn_vectors(drop_turn_vectors);
    let report = py
        .allow_threads(move || Core::compact_file_with_key_and_options(&path, &key, opts))
        .map_err(to_py)?;
    compact_report_dict(py, report)
}

/// v0.21.0 (13.7): merge two diverged copies of one brain, `a` and `b`,
/// into a new file at `out`, leaving both as they were. `a` opens with
/// `passphrase` or `key` (32 bytes), and so does the output; `b` with
/// `b_passphrase` or `b_key` (a copy rekeyed since), else with `a`'s.
/// Merge copies, not a brain in use: each input is held for readers while
/// it's read.
///
/// Returns the report as a dict: `merged`, `both`, `a_only` and `b_only`
/// (ids), `conflicts` (by kind), `conflict_ids`, `removed` (ids),
/// `dropped`, `kept_keys`, `renamed`, `after_cycles`, `lead_ms` and
/// `hlc_since` (one per input), `older_deletes` (older deletes kept as
/// tombstones), `settled` (conflict copies settled since, ids),
/// `conflict_labels` (a flagged record's key, task slug or finding id, by
/// id) and `local` (each input's claims and presence, which the output
/// takes from `a` and the merged count leaves out). Raises
/// `InvalidArgumentError` with the reason when the merge is refused (not
/// one brain, different embedders, a copy older than format 9, an output
/// that exists).
#[pyfunction]
#[pyo3(signature = (a, b, out, *, passphrase=None, key=None, b_passphrase=None, b_key=None))]
#[allow(clippy::too_many_arguments)]
fn merge_files(
    py: Python<'_>,
    a: &str,
    b: &str,
    out: &str,
    passphrase: Option<&str>,
    key: Option<&[u8]>,
    b_passphrase: Option<&str>,
    b_key: Option<&[u8]>,
) -> PyResult<PyObject> {
    enum S {
        P(String),
        K([u8; 32]),
    }
    fn as_secret(s: &S) -> mnemo_core::MergeSecret<'_> {
        match s {
            S::P(p) => mnemo_core::MergeSecret::Passphrase(p.as_str()),
            S::K(k) => mnemo_core::MergeSecret::Key(k),
        }
    }
    let pick = |p: Option<&str>, k: Option<&[u8]>, which: &str| -> PyResult<Option<S>> {
        match (p, k) {
            (Some(_), Some(_)) => Err(PyValueError::new_err(format!(
                "merge_files: give {which}'s passphrase or its key, not both"
            ))),
            (Some(p), None) => Ok(Some(S::P(p.to_string()))),
            (None, Some(k)) => Ok(Some(S::K(key_from_bytes(k)?))),
            (None, None) => Ok(None),
        }
    };
    let sa = pick(passphrase, key, "a")?
        .ok_or_else(|| PyValueError::new_err("merge_files: give a's passphrase= or key="))?;
    let sb = pick(b_passphrase, b_key, "b")?;
    let (a, b, out) = (a.to_string(), b.to_string(), out.to_string());
    let report = py
        .allow_threads(move || {
            let second = sb.as_ref().unwrap_or(&sa);
            Core::merge_files(
                &a,
                as_secret(&sa),
                &b,
                as_secret(second),
                &out,
                &mnemo_core::MergeOptions::default(),
            )
        })
        .map_err(to_py)?;
    let ids = |v: &[mnemo_core::Ulid]| v.iter().map(|u| u.to_string()).collect::<Vec<_>>();
    let d = PyDict::new_bound(py);
    d.set_item("merged", report.merged)?;
    d.set_item("both", report.both)?;
    d.set_item("a_only", ids(&report.a_only))?;
    d.set_item("b_only", ids(&report.b_only))?;
    let conflicts = PyDict::new_bound(py);
    for (k, n) in &report.conflicts {
        conflicts.set_item(k, n)?;
    }
    d.set_item("conflicts", conflicts)?;
    d.set_item("conflict_ids", ids(&report.conflict_ids))?;
    d.set_item("removed", ids(&report.removed))?;
    d.set_item("dropped", report.dropped)?;
    let kept = PyList::empty_bound(py);
    for k in &report.kept_keys {
        let e = PyDict::new_bound(py);
        e.set_item("key", &k.key)?;
        e.set_item("owner", &k.owner)?;
        e.set_item("deleted_in", k.deleted_in.as_str())?;
        e.set_item("kept", ids(&k.kept))?;
        kept.append(e)?;
    }
    d.set_item("kept_keys", kept)?;
    let renamed = PyList::empty_bound(py);
    for r in &report.renamed {
        let e = PyDict::new_bound(py);
        e.set_item("kind", &r.kind)?;
        e.set_item("from", &r.from)?;
        e.set_item("to", &r.to)?;
        e.set_item("id", r.id.to_string())?;
        renamed.append(e)?;
    }
    d.set_item("renamed", renamed)?;
    d.set_item("after_cycles", report.after_cycles.clone())?;
    d.set_item("lead_ms", report.lead_ms.to_vec())?;
    d.set_item("hlc_since", report.hlc_since.to_vec())?;
    d.set_item("older_deletes", report.older_deletes)?;
    d.set_item("settled", ids(&report.settled))?;
    let labels = PyDict::new_bound(py);
    for (u, l) in &report.conflict_labels {
        labels.set_item(u.to_string(), l)?;
    }
    d.set_item("conflict_labels", labels)?;
    d.set_item("local", report.local.to_vec())?;
    Ok(d.into_any().unbind())
}

/// Report this build's cryptographic backend configuration.
///
/// Returns a dict with the mnemo-engine version, the target triple
/// the wheel was built for, and the AES / PMULL backends in use. On
/// ARMv8 builds compiled with `--cfg aes_armv8 --cfg polyval_armv8`
/// (the default for mnemo's own CI + release wheels) the `aes` and
/// `polyval` crates emit hardware instructions; otherwise they run a
/// constant-time software fallback at ~5x the cost per page.
///
/// Call this to confirm a wheel installed from PyPI picked up the
/// hardware path — e.g. `mnemo.build_info()["aes_backend"]` should
/// read `"armv8 hardware"` on Apple Silicon.
#[pyfunction]
fn build_info(py: Python<'_>) -> PyResult<PyObject> {
    let bi = mnemo_core::build_info();
    let d = PyDict::new_bound(py);
    d.set_item("version", bi.version)?;
    d.set_item("target", bi.target)?;
    d.set_item("aes_backend", bi.aes_backend)?;
    d.set_item("polyval_backend", bi.polyval_backend)?;
    Ok(d.into_any().unbind())
}

/// The `mnemo_engine` Python extension module. Renamed in v0.7.0 by
/// PR NAME-1 — see the DECISION entry 2026-11-05 in PLAN.md for the
/// rationale. The old `import mnemo` works for the whole v0.7.x
/// series via a pure-Python shim that re-exports this module and
/// emits one `DeprecationWarning` on import; the alias is removed in
/// v0.8.0.
/// v0.25.0 (`REV-016.1`, `REV-029.1..4`): session-side set of an optional
/// primary `.mnemo` brain plus zero or more independently locked attached
/// brains (`:ro` by default, `:rw` explicit opt-in).
#[pyclass(name = "BrainSet")]
struct PyBrainSet {
    inner: Option<mnemo_core::BrainSet>,
    embedder: Option<std::sync::Arc<dyn Embedder>>,
    shared_opts: SharedOptions,
}

impl PyBrainSet {
    fn set(&self) -> PyResult<&mnemo_core::BrainSet> {
        self.inner
            .as_ref()
            .ok_or_else(|| PyRuntimeError::new_err("BrainSet is closed"))
    }

    fn set_mut(&mut self) -> PyResult<&mut mnemo_core::BrainSet> {
        self.inner
            .as_mut()
            .ok_or_else(|| PyRuntimeError::new_err("BrainSet is closed"))
    }
}

fn resolve_py_secret(
    path: &std::path::Path,
    passphrase: Option<&str>,
    key: Option<&[u8]>,
) -> mnemo_core::Result<mnemo_core::keys::Secret> {
    if let Some(k) = key {
        if k.len() != 32 {
            return Err(mnemo_core::MnemoError::Invalid(format!(
                "key must be 32 bytes (got {})",
                k.len()
            )));
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(k);
        return Ok(mnemo_core::keys::Secret::from_key(arr));
    }
    if let Some(pp) = passphrase {
        return Ok(mnemo_core::keys::Secret::from_passphrase(pp));
    }
    let store = mnemo_core::keys::default_store();
    match mnemo_core::keys::resolve(
        path,
        store.as_deref(),
        mnemo_core::keys::CLI_COMMAND_TIMEOUT,
    )? {
        mnemo_core::keys::Resolution::Found(r) => Ok(r.secret),
        mnemo_core::keys::Resolution::NoSource { .. } => {
            Err(mnemo_core::MnemoError::Invalid(format!(
                "no secret available for {}: pass passphrase=... or key=...",
                path.display()
            )))
        }
    }
}

fn federated_result_to_py(
    py: Python<'_>,
    res: mnemo_core::FederatedRecallResult,
    budgeted: bool,
) -> PyResult<PyObject> {
    let mut hits = Vec::with_capacity(res.hits.len());
    for h in res.hits {
        let dict = memory_to_dict(py, &h.hit.memory)?;
        let bound = dict.bind(py);
        bound.set_item("score", h.hit.score)?;
        bound.set_item("similarity", h.hit.similarity)?;
        bound.set_item("brain", h.brain)?;
        bound.set_item("brain_mode", h.mode.as_str())?;
        bound.set_item("lexical_fallback", h.lexical_fallback)?;
        hits.push(dict);
    }
    if !budgeted {
        return Ok(PyList::new_bound(py, hits).into_any().unbind());
    }
    let brains_list = PyList::empty_bound(py);
    for b in res.brains {
        let bd = PyDict::new_bound(py);
        bd.set_item("alias", b.alias)?;
        bd.set_item("mode", b.mode.as_str())?;
        bd.set_item("healthy", b.healthy)?;
        bd.set_item("hit_count", b.hit_count)?;
        bd.set_item("degraded_lexical", b.degraded_lexical)?;
        bd.set_item("degraded_reason", b.degraded_reason)?;
        brains_list.append(bd)?;
    }
    let out = PyDict::new_bound(py);
    out.set_item("hits", PyList::new_bound(py, hits))?;
    out.set_item("truncated", res.truncated)?;
    out.set_item("brains", brains_list)?;
    Ok(out.into_any().unbind())
}

#[pymethods]
impl PyBrainSet {
    /// Create a session-side `BrainSet` with an optional primary `.mnemo` path.
    /// Pass `primary_path=None` for an unbound primary (read-only attached recall
    /// or explicit `:rw` attached writes).
    #[new]
    #[pyo3(signature = (primary_path=None, passphrase=None, *, key=None, allow_network_fs=false))]
    fn new(
        primary_path: Option<String>,
        passphrase: Option<String>,
        key: Option<Vec<u8>>,
        allow_network_fs: bool,
    ) -> PyResult<Self> {
        let mut opts = SharedOptions::default();
        opts.allow_network_fs = allow_network_fs;
        let primary = match primary_path {
            Some(p) => {
                let expanded = mnemo_core::brain_set::expand_tilde(&p).map_err(to_py)?;
                let path = expanded.as_path();
                let secret = resolve_py_secret(path, passphrase.as_deref(), key.as_deref())
                    .map_err(to_py)?;
                let sh = match &secret {
                    mnemo_core::keys::Secret::Passphrase(pp) => {
                        Core::open_shared(path, pp, opts.clone()).map_err(to_py)?
                    }
                    mnemo_core::keys::Secret::Key(k) => {
                        Core::open_shared_with_key(path, k, opts.clone()).map_err(to_py)?
                    }
                };
                Some(sh)
            }
            None => None,
        };
        let mut inner = mnemo_core::BrainSet::new(primary).map_err(to_py)?;
        inner.set_workspace_root(mnemo_core::detect_workspace_root_from_cwd());
        Ok(Self {
            inner: Some(inner),
            embedder: None,
            shared_opts: opts,
        })
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (_exc_type=None, _exc_val=None, _exc_tb=None))]
    fn __exit__(
        &mut self,
        _exc_type: Option<&Bound<'_, PyAny>>,
        _exc_val: Option<&Bound<'_, PyAny>>,
        _exc_tb: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<bool> {
        self.close();
        Ok(false)
    }

    /// Release all handles held by this `BrainSet`.
    fn close(&mut self) {
        self.inner = None;
        self.embedder = None;
    }

    /// Register a Python embedder used for embed-once `recall_text` and
    /// `remember_text`.
    #[pyo3(signature = (fn_, name, dimensions, normalize=true, query_fn=None, query_convention=None))]
    fn set_embedder(
        &mut self,
        fn_: Py<PyAny>,
        name: String,
        dimensions: usize,
        normalize: bool,
        query_fn: Option<Py<PyAny>>,
        query_convention: Option<String>,
    ) -> PyResult<()> {
        let query_convention = match (&query_fn, query_convention) {
            (Some(_), Some(c)) if !c.is_empty() => c,
            (None, None) => String::new(),
            (None, Some(c)) if c.is_empty() => String::new(),
            _ => {
                return Err(PyValueError::new_err(
                    "pass query_fn and query_convention together, or neither",
                ))
            }
        };
        let identity = EmbedderIdentity {
            name,
            dimensions,
            normalize,
            query_convention,
        };
        let emb: std::sync::Arc<dyn Embedder> = std::sync::Arc::new(PyFnEmbedder {
            identity,
            callback: fn_,
            query_callback: query_fn,
        });
        self.set_mut()?.set_embedder(std::sync::Arc::clone(&emb));
        self.embedder = Some(emb);
        Ok(())
    }

    /// Attach an extra `.mnemo` brain under `alias` (`mode='ro'` default or
    /// `'rw'`). Missing/unreadable/locked files degrade gracefully without
    /// failing primary operations.
    #[pyo3(signature = (alias, path, mode="ro", passphrase=None, *, key=None))]
    fn attach<'py>(
        mut slf: PyRefMut<'py, Self>,
        alias: &str,
        path: &str,
        mode: &str,
        passphrase: Option<String>,
        key: Option<Vec<u8>>,
    ) -> PyResult<PyRefMut<'py, Self>> {
        let attach_mode = match mode {
            "ro" => mnemo_core::AttachMode::ReadOnly,
            "rw" => mnemo_core::AttachMode::ReadWrite,
            other => {
                return Err(PyValueError::new_err(format!(
                    "invalid attach mode '{other}' (expected 'ro' or 'rw')"
                )))
            }
        };
        let spec = mnemo_core::AttachSpec::new(alias, path, attach_mode).map_err(to_py)?;
        let opts = slf.shared_opts.clone();
        slf.set_mut()?
            .attach_with_resolver(
                spec,
                |p| resolve_py_secret(p, passphrase.as_deref(), key.as_deref()),
                opts,
            )
            .map_err(to_py)?;
        Ok(slf)
    }

    /// Run calibrated embed-once federated recall by text across primary +
    /// healthy attached brains (or lexical BM25 fallback when no embedder is
    /// registered). Returns a list of hit dicts (with `brain`, `brain_mode`,
    /// `lexical_fallback`) or `{hits, truncated, brains}` when `max_bytes` is
    /// set.
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (query, top_k=10, *, max_bytes=None, brain=None,
                        memory_types=None, agent_id=None, filter=None,
                        keywords=None, visibility=None, confirmed_only=false))]
    fn recall_text(
        slf: Py<Self>,
        py: Python<'_>,
        query: &str,
        top_k: usize,
        max_bytes: Option<usize>,
        brain: Option<String>,
        memory_types: Option<Vec<String>>,
        agent_id: Option<String>,
        filter: Option<Bound<'_, PyDict>>,
        keywords: Option<String>,
        visibility: Option<Vec<String>>,
        confirmed_only: bool,
    ) -> PyResult<PyObject> {
        let has_embedder = {
            let s = slf.borrow(py);
            let _ = s.set()?;
            s.embedder.is_some()
        };
        let vis = vis_arg(visibility)?;
        // RB-025.3: pass empty vector + `.text(query)` into `BrainSet::recall`
        // so `BrainSet::recall` embeds once via `PyFnEmbedder` (which cleanly
        // re-acquires the GIL inside `allow_threads`) and stamps
        // `query_embedder_id = Some(emb.identity())` for same-dim cross-embedder
        // calibrated BM25 fallback.
        let mut req = RecallRequest::new(Vec::new())
            .visibility(vis)
            .text(query)
            .top_k(top_k)
            .track_access(false);
        if confirmed_only {
            req = req.confirmed_only(true);
        }
        if let Some(k) = keywords {
            req = req.keywords(k);
        } else if !has_embedder {
            req = req.keywords(query);
        }
        if let Some(types) = memory_types {
            let parsed: PyResult<Vec<MemoryType>> = types.iter().map(|t| parse_type(t)).collect();
            req = req.types(parsed?);
        }
        if let Some(a) = agent_id {
            req = req.agent(a);
        }
        if let Some(fd) = filter {
            req = req.filter(filter_from_py_dict(&fd)?);
        }
        let budgeted = max_bytes.is_some();
        if let Some(b) = max_bytes {
            req = req.max_bytes(b);
        }
        let mut fed_req = mnemo_core::FederatedRecallRequest::new(req);
        if let Some(b) = brain {
            fed_req = fed_req.brain(b);
        }
        let mut s = slf.borrow_mut(py);
        let set = s.set_mut()?;
        let res = py.allow_threads(|| set.recall(&fed_req)).map_err(to_py)?;
        drop(s);
        federated_result_to_py(py, res, budgeted)
    }

    /// Run federated recall using an explicit query vector.
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (vector, top_k=10, *, max_bytes=None, brain=None,
                        memory_types=None, agent_id=None, filter=None,
                        keywords=None, visibility=None, confirmed_only=false))]
    fn recall(
        slf: Py<Self>,
        py: Python<'_>,
        vector: Vec<f32>,
        top_k: usize,
        max_bytes: Option<usize>,
        brain: Option<String>,
        memory_types: Option<Vec<String>>,
        agent_id: Option<String>,
        filter: Option<Bound<'_, PyDict>>,
        keywords: Option<String>,
        visibility: Option<Vec<String>>,
        confirmed_only: bool,
    ) -> PyResult<PyObject> {
        let vis = vis_arg(visibility)?;
        let mut req = RecallRequest::new(vector)
            .visibility(vis)
            .top_k(top_k)
            .track_access(false);
        if confirmed_only {
            req = req.confirmed_only(true);
        }
        if let Some(k) = keywords {
            req = req.keywords(k);
        }
        if let Some(types) = memory_types {
            let parsed: PyResult<Vec<MemoryType>> = types.iter().map(|t| parse_type(t)).collect();
            req = req.types(parsed?);
        }
        if let Some(a) = agent_id {
            req = req.agent(a);
        }
        if let Some(fd) = filter {
            req = req.filter(filter_from_py_dict(&fd)?);
        }
        let budgeted = max_bytes.is_some();
        if let Some(b) = max_bytes {
            req = req.max_bytes(b);
        }
        let mut fed_req = mnemo_core::FederatedRecallRequest::new(req);
        if let Some(b) = brain {
            fed_req = fed_req.brain(b);
        }
        let mut s = slf.borrow_mut(py);
        let set = s.set_mut()?;
        let res = py.allow_threads(|| set.recall(&fed_req)).map_err(to_py)?;
        drop(s);
        federated_result_to_py(py, res, budgeted)
    }

    /// Store a memory strictly in one brain: `brain=None` or `'primary'`
    /// targets primary; an explicit alias targets that `:rw` attached brain
    /// only (refusing `:ro` with `ReadOnlyError` and never falling back).
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (text, kind="semantic", *, brain=None, vector=None,
                        agent_id=None, importance=None, session_id=None,
                        ttl_secs=None, shared=false, metadata=None,
                        key=None, visibility=None, refs=None,
                        epistemic=None, confirm=false, confirmed_by=None))]
    fn remember_text(
        slf: Py<Self>,
        py: Python<'_>,
        text: String,
        kind: &str,
        brain: Option<String>,
        vector: Option<Vec<f32>>,
        agent_id: Option<String>,
        importance: Option<f32>,
        session_id: Option<String>,
        ttl_secs: Option<i64>,
        shared: bool,
        metadata: Option<Bound<'_, PyDict>>,
        key: Option<String>,
        visibility: Option<String>,
        refs: Option<Vec<String>>,
        epistemic: Option<String>,
        confirm: bool,
        confirmed_by: Option<String>,
    ) -> PyResult<PyObject> {
        let mt = parse_type(kind)?;
        let fresh = fresh_keys(visibility, None, None)?;
        // RB-028.1: compute BrainSet union-strictest policy (primary + target)
        // and evaluate text reject/redact BEFORE invoking the Python embedder!
        let (effective, text, emb_opt) = {
            let mut s = slf.borrow_mut(py);
            let effective = s
                .set_mut()?
                .effective_write_policy(brain.as_deref())
                .map_err(to_py)?;
            let clean_text = if effective.has_text_rules() {
                let out = effective.evaluate_text(&text);
                if !out.rejected_classes.is_empty() {
                    return Err(to_py(mnemo_core::PrivacyPolicy::format_reject_error(
                        &out.rejected_classes,
                    )));
                }
                out.text
            } else {
                text
            };
            let emb = if vector.is_none() {
                Some(s.embedder.clone().ok_or_else(|| {
                    exc::InvalidArgumentError::new_err(
                        "remember_text requires set_embedder(...) or explicit vector=...",
                    )
                })?)
            } else {
                None
            };
            (effective, clean_text, emb)
        }; // PyRefMut drops before calling Python embedder
        let (vec, emb_identity) = match (vector, emb_opt) {
            (Some(v), _) => (v, None),
            (None, Some(emb)) => {
                let eid = emb.identity();
                let mut vs = emb.embed(&[text.as_str()]).map_err(to_py)?;
                let v = vs.pop().ok_or_else(|| {
                    PyRuntimeError::new_err("embedder returned no vector for input text")
                })?;
                (v, Some(eid))
            }
            (None, None) => unreachable!(),
        };
        let mut memory = Memory::new(text, mt, vec);
        memory.metadata.extend(fresh);
        if let Some(a) = agent_id {
            memory = memory.with_agent(a);
        }
        if let Some(i) = importance {
            memory = memory.with_importance(i);
        }
        if let Some(sess) = session_id {
            memory = memory.with_session(sess);
        }
        if let Some(t) = ttl_secs {
            memory = memory.with_ttl(t);
        }
        if shared {
            memory = memory.with_scope(Scope::Shared);
        }
        if let Some(dict) = metadata {
            for (k, v) in dict.iter() {
                memory
                    .metadata
                    .insert(k.extract::<String>()?, py_to_json(&v)?);
            }
        }
        let confirm_opts =
            apply_provenance_opts(&mut memory, refs, epistemic, confirm, confirmed_by)?;
        let mut s = slf.borrow_mut(py);
        let target = s.set_mut()?.write_target(brain.as_deref()).map_err(to_py)?;
        match key {
            None => {
                let id = target
                    .write(|db| {
                        let mut memory = memory;
                        db.enforce_write_policy(&mut memory, Some(&effective))?;
                        if let Some(ref eid) = emb_identity {
                            db.ensure_embedder_identity(eid)?;
                        }
                        let id = db.remember_with_extra_policy(memory, &effective)?;
                        if let Some(co) = confirm_opts {
                            db.confirm_memory(&id.to_string(), co)?;
                        }
                        Ok(id)
                    })
                    .map_err(to_py)?;
                Ok(id.to_string().into_py(py))
            }
            Some(k) => {
                let (id, outcome) = target
                    .write(|db| {
                        let mut memory = memory;
                        db.enforce_write_policy(&mut memory, Some(&effective))?;
                        if let Some(ref eid) = emb_identity {
                            db.ensure_embedder_identity(eid)?;
                        }
                        let (id, outcome) =
                            db.remember_keyed_with_extra_policy(memory, &k, &effective)?;
                        if let Some(co) = confirm_opts {
                            confirm_keyed_if_needed(db, &id, outcome, co)?;
                        }
                        Ok((id, outcome))
                    })
                    .map_err(to_py)?;
                let out = PyDict::new_bound(py);
                out.set_item("id", id.to_string())?;
                out.set_item("outcome", write_outcome_str(outcome))?;
                Ok(out.into_any().unbind())
            }
        }
    }

    /// v0.27.0 (`RB-027.4`): federated Decision Provenance (`why`) across
    /// primary + healthy attached brains, enforcing `VisibilitySet::DEFAULT`,
    /// the strict `[Unknown]` gate, and full secret/home-path redaction.
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (target, *, as_of=None, between=None, budget_bytes=6144,
                        brain=None, workdir=None, agent_id=None))]
    fn why(
        slf: Py<Self>,
        py: Python<'_>,
        target: &str,
        as_of: Option<i64>,
        between: Option<String>,
        budget_bytes: usize,
        brain: Option<String>,
        workdir: Option<String>,
        agent_id: Option<String>,
    ) -> PyResult<PyObject> {
        let mut opts = mnemo_core::WhyOptions::new(target).budget(budget_bytes);
        if let Some(ts) = as_of {
            opts = opts.as_of(ts);
        }
        if let Some(ref b) = between {
            let (s, e) = mnemo_core::parse_between(b).map_err(to_py)?;
            opts = opts.between(s, e);
        }
        if let Some(ref b) = brain {
            opts = opts.brain(b.clone());
        }
        if let Some(ref dir) = workdir {
            opts = opts.workdir(std::path::PathBuf::from(dir));
        }
        if let Some(ref aid) = agent_id {
            opts = opts.agent_id(aid.clone());
        }
        let mut s = slf.borrow_mut(py);
        let set = s.set_mut()?;
        let report = py.allow_threads(|| set.why(&opts)).map_err(to_py)?;
        drop(s);
        why_report_to_py(py, report, budget_bytes)
    }

    /// Return health, mode, live count, and embedder compatibility status for
    /// primary and all attached brains.
    fn status(&mut self, py: Python<'_>) -> PyResult<PyObject> {
        let set = self.set_mut()?;
        let primary_dict = PyDict::new_bound(py);
        primary_dict.set_item("alias", mnemo_core::PRIMARY_ALIAS)?;
        primary_dict.set_item("mode", "rw")?;
        if let Some(p) = set.primary_mut() {
            primary_dict.set_item("bound", true)?;
            match p.read(|db| {
                let stats = db.stats()?;
                let counts = db.kind_counts()?;
                let emb = db.embedder_identity()?;
                Ok((
                    stats.memories.saturating_sub(counts.tombstones),
                    stats.dimensions,
                    emb.map(|e| e.name),
                ))
            }) {
                Ok((count, dims, emb)) => {
                    primary_dict.set_item("healthy", true)?;
                    primary_dict.set_item("count", count)?;
                    primary_dict.set_item("dimensions", dims)?;
                    primary_dict.set_item("embedder", emb)?;
                }
                Err(e) => {
                    primary_dict.set_item("healthy", false)?;
                    primary_dict.set_item("degraded_reason", e.to_string())?;
                    primary_dict.set_item("count", py.None())?;
                    primary_dict.set_item("dimensions", py.None())?;
                    primary_dict.set_item("embedder", py.None())?;
                }
            }
        } else {
            primary_dict.set_item("bound", false)?;
            primary_dict.set_item("healthy", false)?;
            primary_dict.set_item("degraded_reason", "unbound")?;
            primary_dict.set_item("count", py.None())?;
            primary_dict.set_item("dimensions", py.None())?;
            primary_dict.set_item("embedder", py.None())?;
        }

        let attached_list = PyList::empty_bound(py);
        for att in set.attached_mut() {
            let d = PyDict::new_bound(py);
            d.set_item("alias", att.alias())?;
            d.set_item("path", att.spec().path.display().to_string())?;
            d.set_item("mode", att.mode().as_str())?;
            match att.status().clone() {
                mnemo_core::AttachedStatus::Healthy {
                    embedder_compatible,
                    ..
                } => {
                    d.set_item("healthy", true)?;
                    d.set_item("degraded_reason", py.None())?;
                    d.set_item("embedder_compatible", embedder_compatible)?;
                    if let Some(sh) = att.handle_mut() {
                        match sh.read(|db| {
                            let stats = db.stats()?;
                            let counts = db.kind_counts()?;
                            let emb = db.embedder_identity()?;
                            Ok((
                                stats.memories.saturating_sub(counts.tombstones),
                                stats.dimensions,
                                emb.map(|e| e.name),
                            ))
                        }) {
                            Ok((count, dims, emb)) => {
                                d.set_item("count", count)?;
                                d.set_item("dimensions", dims)?;
                                d.set_item("embedder", emb)?;
                            }
                            Err(e) => {
                                d.set_item("healthy", false)?;
                                d.set_item("degraded_reason", e.to_string())?;
                                d.set_item("count", py.None())?;
                                d.set_item("dimensions", py.None())?;
                                d.set_item("embedder", py.None())?;
                            }
                        }
                    }
                }
                mnemo_core::AttachedStatus::Degraded { reason, .. } => {
                    d.set_item("healthy", false)?;
                    d.set_item("degraded_reason", reason)?;
                    d.set_item("embedder_compatible", false)?;
                    d.set_item("count", py.None())?;
                    d.set_item("dimensions", py.None())?;
                    d.set_item("embedder", py.None())?;
                }
                _ => {
                    d.set_item("healthy", false)?;
                    d.set_item("degraded_reason", "unknown status")?;
                    d.set_item("embedder_compatible", false)?;
                    d.set_item("count", py.None())?;
                    d.set_item("dimensions", py.None())?;
                    d.set_item("embedder", py.None())?;
                }
            }
            attached_list.append(d)?;
        }

        let out = PyDict::new_bound(py);
        out.set_item("primary", primary_dict)?;
        out.set_item("attached", attached_list)?;
        Ok(out.into_any().unbind())
    }
}

#[pymodule]
fn mnemo_engine(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add("MnemoError", py.get_type_bound::<exc::MnemoError>())?;
    m.add(
        "FormatTooOldError",
        py.get_type_bound::<exc::FormatTooOldError>(),
    )?;
    m.add(
        "UnsupportedVersionError",
        py.get_type_bound::<exc::UnsupportedVersionError>(),
    )?;
    m.add(
        "EmbedderMismatchError",
        py.get_type_bound::<exc::EmbedderMismatchError>(),
    )?;
    m.add(
        "WrongPassphraseError",
        py.get_type_bound::<exc::WrongPassphraseError>(),
    )?;
    m.add("LockedError", py.get_type_bound::<exc::LockedError>())?;
    m.add("ReadOnlyError", py.get_type_bound::<exc::ReadOnlyError>())?;
    m.add(
        "NeedsWriteOpenError",
        py.get_type_bound::<exc::NeedsWriteOpenError>(),
    )?;
    m.add("CorruptError", py.get_type_bound::<exc::CorruptError>())?;
    m.add(
        "NotAMnemoFileError",
        py.get_type_bound::<exc::NotAMnemoFileError>(),
    )?;
    m.add("NotFoundError", py.get_type_bound::<exc::NotFoundError>())?;
    m.add(
        "DimensionMismatchError",
        py.get_type_bound::<exc::DimensionMismatchError>(),
    )?;
    m.add(
        "InvalidArgumentError",
        py.get_type_bound::<exc::InvalidArgumentError>(),
    )?;
    m.add("CancelledError", py.get_type_bound::<exc::CancelledError>())?;
    m.add(
        "UnsupportedError",
        py.get_type_bound::<exc::UnsupportedError>(),
    )?;
    m.add(
        "MaybeStoredError",
        py.get_type_bound::<exc::MaybeStoredError>(),
    )?;
    m.add("ReplacedError", py.get_type_bound::<exc::ReplacedError>())?;
    m.add(
        "ReplacedDuringWriteError",
        py.get_type_bound::<exc::ReplacedDuringWriteError>(),
    )?;
    m.add_class::<Mnemo>()?;
    m.add_class::<PyBrainSet>()?;
    m.add_class::<CancelToken>()?;
    m.add_class::<Session>()?;
    m.add_class::<Turn>()?;
    m.add_function(wrap_pyfunction!(open, m)?)?;
    m.add_function(wrap_pyfunction!(open_with_key, m)?)?;
    m.add_function(wrap_pyfunction!(generate_key, m)?)?;
    m.add_function(wrap_pyfunction!(key_opens, m)?)?;
    m.add_function(wrap_pyfunction!(compact_file, m)?)?;
    m.add_function(wrap_pyfunction!(compact_file_with_key, m)?)?;
    m.add_function(wrap_pyfunction!(merge_files, m)?)?;
    m.add_function(wrap_pyfunction!(build_info, m)?)?;
    m.add_function(wrap_pyfunction!(install_builtin_embedder, m)?)?;
    m.add_function(wrap_pyfunction!(builtin_embedder_info, m)?)?;
    #[cfg(feature = "dev-hooks")]
    m.add_function(wrap_pyfunction!(_dev_set_writes_until_fail, m)?)?;
    #[cfg(feature = "dev-hooks")]
    m.add_function(wrap_pyfunction!(_dev_rename_after_next_shared_commit, m)?)?;
    #[cfg(feature = "dev-hooks")]
    m.add_function(wrap_pyfunction!(_dev_rename_before_next_shared_commit, m)?)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
