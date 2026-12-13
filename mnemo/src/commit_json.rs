//! Shared JSON parser for atomic provenance commits (`CommitBatch`), used by
//! both MCP `commit_deltas` and CLI `mnemo commit --from-json` (`REV-034.1`,
//! `REV-036.1`).

use serde_json::Value;

use crate::error::{MnemoError, Result};
use crate::memory::{
    check_caller_key, parse_duration_secs, valid_agent_id, CommitBatch, EssenceOp, EssenceOpKind,
    EssenceScope, EssenceSection, KeyedMemory, Memory, MemoryType, Scope, ThreadTurn, TurnPolicy,
    MNEMO_META_AS_OF, MNEMO_META_EPISTEMIC, MNEMO_META_LINKS, MNEMO_META_PINNED,
    MNEMO_META_PIN_SCOPE, MNEMO_META_REFS, MNEMO_META_REVIEW_BY, MNEMO_META_VISIBILITY,
};
use crate::provenance::parse_date_ymd;
use crate::Ulid;

/// Parse a JSON unix timestamp (seconds) or `"YYYY-MM-DD"` date string into unix seconds.
pub fn parse_timestamp_or_date(ctx: &str, field: &str, v: &Value) -> Result<i64> {
    if let Some(n) = v.as_i64() {
        if n < 0 {
            return Err(MnemoError::Invalid(format!(
                "{ctx} '{field}' must be >= 0 (got {n})"
            )));
        }
        return Ok(n);
    }
    if let Some(s) = v.as_str() {
        return parse_date_ymd(s).map_err(|e| MnemoError::Invalid(format!("{ctx} '{field}': {e}")));
    }
    Err(MnemoError::Invalid(format!(
        "{ctx} '{field}' must be unix seconds (integer) or YYYY-MM-DD string"
    )))
}

/// Parse a JSON positive integer TTL (seconds) or duration string (e.g. `"30d"`, `"24h"`).
pub fn parse_ttl_value(ctx: &str, field: &str, v: &Value) -> Result<i64> {
    if let Some(n) = v.as_i64() {
        if n <= 0 {
            return Err(MnemoError::Invalid(format!(
                "{ctx} '{field}' must be positive seconds (got {n})"
            )));
        }
        return Ok(n);
    }
    if let Some(s) = v.as_str() {
        return parse_duration_secs(s)
            .map_err(|e| MnemoError::Invalid(format!("{ctx} '{field}': {e}")));
    }
    Err(MnemoError::Invalid(format!(
        "{ctx} '{field}' must be positive integer seconds or a duration string (e.g. '30d', '24h')"
    )))
}

fn parse_string_list(ctx: &str, field: &str, v: &Value) -> Result<Vec<Value>> {
    let arr = v.as_array().ok_or_else(|| {
        MnemoError::Invalid(format!("{ctx} '{field}' must be an array of strings"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| {
            MnemoError::Invalid(format!("{ctx} '{field}' entries must be strings"))
        })?;
        out.push(Value::String(s.to_string()));
    }
    Ok(out)
}

/// Parse a JSON object into a [`CommitBatch`] with full v0.26.0/v0.28.0
/// provenance parity (`refs`, `links`, `epistemic`, `confirm`, `confirmed_by`,
/// `as_of`, `review_by`, `ttl_secs`/`expires`, `visibility`, `pinned`,
/// `pin_scope`, `event_id`, `commit_message`, `dry_run`).
///
/// `facts[].memory_type` defaults to `"semantic"` when omitted.
pub fn parse_commit_batch_json(
    args: &Value,
    default_agent: Option<&str>,
    default_confirmed_via: &str,
) -> Result<CommitBatch> {
    let root = args.as_object().ok_or_else(|| {
        MnemoError::Invalid("commit_deltas: payload must be a JSON object".into())
    })?;
    let mut batch = CommitBatch::default();

    // facts
    if let Some(raw_facts) = root.get("facts") {
        let arr = raw_facts
            .as_array()
            .ok_or_else(|| MnemoError::Invalid("commit_deltas: 'facts' must be an array".into()))?;
        for (i, f) in arr.iter().enumerate() {
            let ctx = format!("commit_deltas: facts[{i}]");
            let obj = f
                .as_object()
                .ok_or_else(|| MnemoError::Invalid(format!("{ctx} must be an object")))?;
            let content = obj
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| MnemoError::Invalid(format!("{ctx} missing 'content'")))?;
            let mtype_str = match obj.get("memory_type") {
                None | Some(Value::Null) => "semantic",
                Some(v) => v.as_str().ok_or_else(|| {
                    MnemoError::Invalid(format!("{ctx} 'memory_type' must be a string"))
                })?,
            };
            let mtype = MemoryType::parse(mtype_str).ok_or_else(|| {
                MnemoError::Invalid(format!("{ctx} unknown memory_type '{mtype_str}'"))
            })?;
            let vector = match obj.get("vector") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => v
                    .as_array()
                    .and_then(|a| {
                        a.iter()
                            .map(|x| x.as_f64().map(|f| f as f32))
                            .collect::<Option<Vec<f32>>>()
                    })
                    .ok_or_else(|| {
                        MnemoError::Invalid(format!("{ctx} vector must be an array of numbers"))
                    })?,
            };
            let mut mem = Memory::new(content, mtype, vector);
            let shared = match obj.get("shared") {
                None | Some(Value::Null) => false,
                Some(v) => v.as_bool().ok_or_else(|| {
                    MnemoError::Invalid(format!("{ctx} 'shared' must be a boolean"))
                })?,
            };
            if shared {
                mem = mem.with_scope(Scope::Shared);
            }
            if let Some(v) = obj.get("agent_id").filter(|v| !v.is_null()) {
                let a = v.as_str().ok_or_else(|| {
                    MnemoError::Invalid(format!("{ctx} 'agent_id' must be a string"))
                })?;
                if !valid_agent_id(a) {
                    return Err(MnemoError::Invalid(format!("{ctx} invalid agent_id '{a}'")));
                }
                mem = mem.with_agent(a);
            } else if !shared {
                if let Some(da) = default_agent {
                    mem = mem.with_agent(da);
                }
            }
            if let Some(v) = obj.get("session_id").filter(|v| !v.is_null()) {
                let s = v.as_str().ok_or_else(|| {
                    MnemoError::Invalid(format!("{ctx} 'session_id' must be a string"))
                })?;
                mem = mem.with_session(s);
            }
            if let Some(v) = obj.get("importance").filter(|v| !v.is_null()) {
                let imp = v.as_f64().ok_or_else(|| {
                    MnemoError::Invalid(format!("{ctx} 'importance' must be a number"))
                })?;
                if !(0.0..=1.0).contains(&imp) {
                    return Err(MnemoError::Invalid(format!(
                        "{ctx} 'importance' must be within 0.0..=1.0"
                    )));
                }
                mem = mem.with_importance(imp as f32);
            }
            if let Some(v) = obj.get("metadata").filter(|v| !v.is_null()) {
                let meta = v.as_object().ok_or_else(|| {
                    MnemoError::Invalid(format!("{ctx} 'metadata' must be an object"))
                })?;
                for (k, mv) in meta {
                    mem.metadata.insert(k.clone(), mv.clone());
                }
            }
            // Provenance & lifecycle fields (v0.26.0 / v0.28.0 parity)
            if let Some(v) = obj.get("refs").filter(|v| !v.is_null()) {
                let list = parse_string_list(&ctx, "refs", v)?;
                let val = Value::Array(list);
                check_caller_key(MNEMO_META_REFS, &val)
                    .map_err(|e| MnemoError::Invalid(format!("{ctx}: {e}")))?;
                mem.metadata.insert(MNEMO_META_REFS.into(), val);
            }
            if let Some(v) = obj.get("links").filter(|v| !v.is_null()) {
                let list = parse_string_list(&ctx, "links", v)?;
                let val = Value::Array(list);
                check_caller_key(MNEMO_META_LINKS, &val)
                    .map_err(|e| MnemoError::Invalid(format!("{ctx}: {e}")))?;
                mem.metadata.insert(MNEMO_META_LINKS.into(), val);
            }
            if let Some(v) = obj.get("epistemic").filter(|v| !v.is_null()) {
                check_caller_key(MNEMO_META_EPISTEMIC, v)
                    .map_err(|e| MnemoError::Invalid(format!("{ctx}: {e}")))?;
                mem.metadata.insert(MNEMO_META_EPISTEMIC.into(), v.clone());
            }
            if let Some(v) = obj.get("as_of").filter(|v| !v.is_null()) {
                let ts = parse_timestamp_or_date(&ctx, "as_of", v)?;
                mem.metadata
                    .insert(MNEMO_META_AS_OF.into(), Value::Number(ts.into()));
            }
            if let Some(v) = obj.get("review_by").filter(|v| !v.is_null()) {
                let ts = parse_timestamp_or_date(&ctx, "review_by", v)?;
                mem.metadata
                    .insert(MNEMO_META_REVIEW_BY.into(), Value::Number(ts.into()));
            }
            let has_ttl = obj.get("ttl_secs").is_some_and(|v| !v.is_null());
            let has_expires = obj.get("expires").is_some_and(|v| !v.is_null());
            if has_ttl && has_expires {
                return Err(MnemoError::Invalid(format!(
                    "{ctx} cannot set both 'ttl_secs' and 'expires'"
                )));
            }
            if let Some(v) = obj.get("ttl_secs").filter(|v| !v.is_null()) {
                mem.ttl_secs = Some(parse_ttl_value(&ctx, "ttl_secs", v)?);
            } else if let Some(v) = obj.get("expires").filter(|v| !v.is_null()) {
                mem.ttl_secs = Some(parse_ttl_value(&ctx, "expires", v)?);
            }
            if let Some(v) = obj.get("visibility").filter(|v| !v.is_null()) {
                check_caller_key(MNEMO_META_VISIBILITY, v)
                    .map_err(|e| MnemoError::Invalid(format!("{ctx}: {e}")))?;
                mem.metadata.insert(MNEMO_META_VISIBILITY.into(), v.clone());
            }
            let pinned_val = match obj.get("pinned").filter(|v| !v.is_null()) {
                Some(v) => {
                    check_caller_key(MNEMO_META_PINNED, v)
                        .map_err(|e| MnemoError::Invalid(format!("{ctx}: {e}")))?;
                    Some(v.as_bool().unwrap_or(false))
                }
                None => None,
            };
            let pin_scope_val = match obj.get("pin_scope").filter(|v| !v.is_null()) {
                Some(v) => {
                    check_caller_key(MNEMO_META_PIN_SCOPE, v)
                        .map_err(|e| MnemoError::Invalid(format!("{ctx}: {e}")))?;
                    Some(v.clone())
                }
                None => None,
            };
            if pinned_val == Some(false) && pin_scope_val.is_some() {
                return Err(MnemoError::Invalid(format!(
                    "{ctx}: cannot set both pinned=false and non-null pin_scope"
                )));
            }
            if pinned_val == Some(true) || pin_scope_val.is_some() {
                mem.metadata
                    .insert(MNEMO_META_PINNED.into(), Value::Bool(true));
                if let Some(scope_v) = pin_scope_val {
                    mem.metadata.insert(MNEMO_META_PIN_SCOPE.into(), scope_v);
                }
            }
            let confirm = match obj.get("confirm") {
                None | Some(Value::Null) => false,
                Some(v) => v.as_bool().ok_or_else(|| {
                    MnemoError::Invalid(format!("{ctx} 'confirm' must be a boolean"))
                })?,
            };
            let confirmed_by = match obj.get("confirmed_by") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_str()
                        .ok_or_else(|| {
                            MnemoError::Invalid(format!("{ctx} 'confirmed_by' must be a string"))
                        })?
                        .to_string(),
                ),
            };
            let confirmed_via = if confirm {
                Some(default_confirmed_via.to_string())
            } else {
                None
            };
            let key = match obj.get("key") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_str()
                        .ok_or_else(|| {
                            MnemoError::Invalid(format!("{ctx} 'key' must be a string"))
                        })?
                        .to_string(),
                ),
            };
            batch.facts.push(KeyedMemory {
                memory: mem,
                key,
                confirm,
                confirmed_by,
                confirmed_via,
            });
        }
    }

    // essence_ops
    if let Some(raw_ops) = root.get("essence_ops") {
        let arr = raw_ops.as_array().ok_or_else(|| {
            MnemoError::Invalid("commit_deltas: 'essence_ops' must be an array".into())
        })?;
        for (i, o) in arr.iter().enumerate() {
            let ctx = format!("commit_deltas: essence_ops[{i}]");
            let obj = o
                .as_object()
                .ok_or_else(|| MnemoError::Invalid(format!("{ctx} must be an object")))?;
            let kind_str = obj
                .get("kind")
                .and_then(Value::as_str)
                .ok_or_else(|| MnemoError::Invalid(format!("{ctx} missing 'kind'")))?;
            let kind = match kind_str {
                "add" => EssenceOpKind::Add,
                "append_timeline" => EssenceOpKind::AppendTimeline,
                "update" => EssenceOpKind::Update,
                "resolve" => EssenceOpKind::Resolve,
                "remove" => EssenceOpKind::Remove,
                other => {
                    return Err(MnemoError::Invalid(format!("{ctx} unknown kind '{other}'")));
                }
            };
            let thread = obj.get("thread").and_then(Value::as_str).map(String::from);
            let project = obj.get("project").and_then(Value::as_bool).unwrap_or(false);
            let scope = match (thread, project) {
                (Some(t), false) => Some(EssenceScope::Thread(t)),
                (None, true) => Some(EssenceScope::Project),
                (None, false) => None,
                (Some(_), true) => {
                    return Err(MnemoError::Invalid(format!(
                        "{ctx} can't set both 'thread' and 'project'"
                    )));
                }
            };
            let section = obj
                .get("section")
                .and_then(Value::as_str)
                .and_then(EssenceSection::parse);
            let id = obj
                .get("id")
                .and_then(Value::as_str)
                .map(Ulid::from_string)
                .transpose()
                .map_err(|_| MnemoError::Invalid(format!("{ctx} 'id' is not a valid ULID")))?;
            let text = obj.get("text").and_then(Value::as_str).map(String::from);
            let refs = obj.get("refs").and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            });
            batch.essence_ops.push(EssenceOp {
                kind,
                scope,
                section,
                id,
                text,
                refs,
            });
        }
    }

    // turns
    if let Some(raw_turns) = root.get("turns") {
        let arr = raw_turns
            .as_array()
            .ok_or_else(|| MnemoError::Invalid("commit_deltas: 'turns' must be an array".into()))?;
        for (i, t) in arr.iter().enumerate() {
            let ctx = format!("commit_deltas: turns[{i}]");
            let obj = t
                .as_object()
                .ok_or_else(|| MnemoError::Invalid(format!("{ctx} must be an object")))?;
            let turn_id = obj
                .get("turn_id")
                .and_then(Value::as_str)
                .ok_or_else(|| MnemoError::Invalid(format!("{ctx} missing 'turn_id'")))?
                .to_string();
            let role = obj
                .get("role")
                .and_then(Value::as_str)
                .ok_or_else(|| MnemoError::Invalid(format!("{ctx} missing 'role'")))?
                .to_string();
            let content = obj
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| MnemoError::Invalid(format!("{ctx} missing 'content'")))?
                .to_string();
            let timestamp = obj.get("timestamp").and_then(Value::as_i64);
            batch.turns.push(ThreadTurn {
                turn_id,
                role,
                content,
                timestamp,
            });
        }
    }

    batch.thread_id = root
        .get("thread_id")
        .and_then(Value::as_str)
        .map(String::from);
    let policy_str = root
        .get("turn_policy")
        .and_then(Value::as_str)
        .unwrap_or("archive");
    batch.turn_policy = match policy_str {
        "archive" => TurnPolicy::Archive,
        "drop" => TurnPolicy::Drop,
        "expire_after" => {
            let ttl = root
                .get("turn_policy_ttl")
                .and_then(Value::as_i64)
                .ok_or_else(|| {
                    MnemoError::Invalid(
                        "commit_deltas: turn_policy='expire_after' requires 'turn_policy_ttl' (seconds)"
                            .into(),
                    )
                })?;
            TurnPolicy::ExpireAfter(ttl)
        }
        other => {
            return Err(MnemoError::Invalid(format!(
                "commit_deltas: unknown turn_policy '{other}'"
            )));
        }
    };

    if let Some(v) = root.get("event_id").filter(|v| !v.is_null()) {
        batch.event_id = Some(
            v.as_str()
                .ok_or_else(|| {
                    MnemoError::Invalid("commit_deltas: 'event_id' must be a string".into())
                })?
                .to_string(),
        );
    }
    if let Some(v) = root
        .get("commit_message")
        .or_else(|| root.get("message"))
        .filter(|v| !v.is_null())
    {
        batch.commit_message = Some(
            v.as_str()
                .ok_or_else(|| {
                    MnemoError::Invalid("commit_deltas: 'commit_message' must be a string".into())
                })?
                .to_string(),
        );
    }
    if let Some(v) = root.get("dry_run").filter(|v| !v.is_null()) {
        batch.dry_run = v.as_bool().ok_or_else(|| {
            MnemoError::Invalid("commit_deltas: 'dry_run' must be a boolean".into())
        })?;
    }

    Ok(batch)
}
