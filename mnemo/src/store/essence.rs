//! Phase 12.7b: essence items (add, append, update, resolve, remove) and the essence render.

use super::*;

/// Split `s` into chunks, each with `<= max_bytes` of UTF-8 content,
/// landing on `char` boundaries. Preserves original ordering; a trailing
/// chunk may be shorter than `max_bytes`.
/// Phase 12.7b helper: pull the `_mnemo.status` string from an
/// essence record. Returns `None` for timeline entries (they have no
/// status) and for malformed records.
pub(super) fn status_of(m: &Memory) -> Option<&str> {
    m.metadata.get(MNEMO_META_STATUS).and_then(|v| v.as_str())
}

/// Phase 12.7b helper: render one essence item as a markdown bullet.
/// Timeline entries get a date tag; section items get `[open]` /
/// `[resolved]` so the reader can scan active work quickly.
fn render_essence_item(section: EssenceSection, m: &Memory, now: i64, ids: bool) -> String {
    // v0.20.2 (G7): with `ids`, the item's full id after its status (or,
    // in the timeline, its date), so `essence update|resolve` needs no list.
    let id = if ids {
        format!("{} ", m.id)
    } else {
        String::new()
    };
    if section == EssenceSection::Timeline {
        let date = format_unix_date(m.created_at);
        format!("- [{date}] {id}{}\n", m.content)
    } else {
        let status = status_of(m).unwrap_or(essence_status::OPEN);
        // 13a (13.6): an item past its review date, or its section's age.
        let stale = crate::memory::stale_since(m, now)
            .map(|t| format!(" [stale since {}]", format_unix_date(t)))
            .unwrap_or_default();
        format!("- [{status}] {id}{}{stale}\n", m.content)
    }
}

/// A section's share of the body budget in a render that doesn't fit
/// whole: intent, conventions and decisions frame the work and get more;
/// the timeline can fold.
fn section_share(section: EssenceSection, body_budget: usize) -> usize {
    match section {
        EssenceSection::Intent => body_budget / 8,
        EssenceSection::Conventions => body_budget / 6,
        EssenceSection::Decisions => body_budget / 4,
        EssenceSection::State => body_budget / 8,
        EssenceSection::Open => body_budget / 8,
        EssenceSection::Next => body_budget / 12,
        EssenceSection::Lessons => body_budget / 12,
        EssenceSection::Timeline => body_budget / 4,
    }
}

/// The sections after `out` (the header and any continuation), in render
/// order. With `body_budget`, each section gets its share plus whatever
/// the sections before it left unused (v0.20.2, G10), and a cut section
/// ends with a line that counts what it left out; without, every item is
/// rendered while it fits `max_bytes`. Returns the render and whether any
/// item was left out.
fn render_sections(
    mut out: String,
    by_section: &std::collections::BTreeMap<&'static str, Vec<Memory>>,
    body_budget: Option<usize>,
    max_bytes: usize,
    now: i64,
    ids: bool,
    include_resolved: bool,
) -> (String, bool) {
    let mut carry = 0usize;
    let mut cut = false;
    for section in EssenceSection::render_order() {
        let share = body_budget.map(|b| section_share(*section, b));
        let items = match by_section.get(section.as_str()) {
            Some(v) if !v.is_empty() => v,
            _ => {
                carry += share.unwrap_or(0);
                continue;
            }
        };
        let budget = share.map_or(usize::MAX, |s| s + carry);
        let section_header = format!("## {}\n", section.as_str());
        if out.len() + section_header.len() > max_bytes {
            cut = true;
            break;
        }
        out.push_str(&section_header);
        let mut used = 0usize;
        let (shown_items, resolved_folded): (Vec<&Memory>, usize) =
            if !include_resolved && *section != EssenceSection::Timeline {
                let mut open = Vec::with_capacity(items.len());
                let mut res = 0usize;
                for m in items {
                    if status_of(m) == Some(essence_status::RESOLVED) {
                        res += 1;
                    } else {
                        open.push(m);
                    }
                }
                (open, res)
            } else {
                (items.iter().collect(), 0)
            };

        let mut rendered = 0usize;
        for item in &shown_items {
            let line = render_essence_item(*section, item, now, ids);
            if used + line.len() > budget || out.len() + line.len() > max_bytes {
                break;
            }
            out.push_str(&line);
            used += line.len();
            rendered += 1;
        }
        if rendered < shown_items.len() {
            cut = true;
            let left = shown_items.len() - rendered;
            let fold = if *section == EssenceSection::Timeline {
                format!("- +{left} earlier milestones\n")
            } else {
                format!("- +{left} more (essence render --budget <bytes>)\n")
            };
            if out.len() + fold.len() <= max_bytes {
                out.push_str(&fold);
                used += fold.len();
            }
        }
        if resolved_folded > 0 {
            let fold = format!("- +{resolved_folded} resolved (essence render --all)\n");
            if out.len() + fold.len() <= max_bytes {
                out.push_str(&fold);
                used += fold.len();
            }
        }
        carry = budget.saturating_sub(used);
        if out.len() < max_bytes {
            out.push('\n');
        }
    }
    (out, cut)
}

/// Minimal unix-seconds → `YYYY-MM-DD` formatter (no chrono/time
/// dependency; mirrors the ISO 8601 parser in `transcript.rs`).
pub(crate) fn format_unix_date(secs: i64) -> String {
    let days_total = secs.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days_total);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Howard Hinnant's `civil_from_days` — inverse of `days_from_civil`,
/// adequate for Gregorian dates since 1970. Pure arithmetic, no
/// dependencies.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

impl Mnemo {
    /// Phase 12.7b: add a new essence item to a section (any section
    /// except [`EssenceSection::Timeline`]). Content ≤
    /// [`memory::ESSENCE_SECTION_MAX_BYTES`] (280 bytes); items over
    /// that are rejected. Starting status is `"open"`.
    ///
    /// Use [`Mnemo::essence_append_timeline`] for timeline entries —
    /// they have a different cap (600 bytes), are append-only, and
    /// carry no status lifecycle.
    pub fn essence_add(
        &mut self,
        scope: EssenceScope,
        section: EssenceSection,
        text: &str,
        refs: Option<Vec<String>>,
    ) -> Result<Ulid> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        Self::check_essence_add(section, text)?;
        if let Some(ref r) = refs {
            self.enforce_refs_ignore(r)?;
        }
        let clean = self.enforce_text_for_write(text, None)?;
        Self::check_essence_add(section, &clean)?;
        self.essence_add_with(scope, section, &clean, refs, None)
    }

    /// [`Mnemo::essence_add`] with the item's vector supplied by the
    /// caller instead of the registered embedder, so a caller can embed
    /// `text` without holding the handle (the UniFFI binding does, as with
    /// [`Mnemo::ingest_thread_with_vectors`]). Same validation, same record.
    pub fn essence_add_with_vector(
        &mut self,
        scope: EssenceScope,
        section: EssenceSection,
        text: &str,
        refs: Option<Vec<String>>,
        vector: Vec<f32>,
    ) -> Result<Ulid> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        Self::check_essence_add(section, text)?;
        if let Some(ref r) = refs {
            self.enforce_refs_ignore(r)?;
        }
        let clean = self.enforce_text_for_write(text, None)?;
        Self::check_essence_add(section, &clean)?;
        self.essence_add_with(scope, section, &clean, refs, Some(vector))
    }

    /// Validation shared by [`Mnemo::essence_add`] and `commit_deltas`.
    pub(super) fn check_essence_add(section: EssenceSection, text: &str) -> Result<()> {
        if section == EssenceSection::Timeline {
            return Err(MnemoError::Invalid(
                "essence_add: use essence_append_timeline for the timeline section".into(),
            ));
        }
        if text.is_empty() {
            return Err(MnemoError::Invalid(
                "essence_add: text must not be empty".into(),
            ));
        }
        if text.len() > section.item_max_bytes() {
            return Err(MnemoError::Invalid(format!(
                "essence_add: '{}' items must be <= {} bytes; got {}",
                section.as_str(),
                section.item_max_bytes(),
                text.len()
            )));
        }
        Ok(())
    }

    /// Write half of `essence_add`, with an optional precomputed vector.
    pub(super) fn essence_add_with(
        &mut self,
        scope: EssenceScope,
        section: EssenceSection,
        text: &str,
        refs: Option<Vec<String>>,
        vector: Option<Vec<f32>>,
    ) -> Result<Ulid> {
        let now = memory::now_secs();
        let mem = self.build_essence_record(scope, section, text, refs, Some(now), vector)?;
        self.put(mem)
    }

    /// Phase 12.7b: append a new timeline entry (append-only
    /// milestone). Content ≤ [`memory::ESSENCE_TIMELINE_MAX_BYTES`]
    /// (600 bytes); entries over that are rejected (not truncated —
    /// truncating a milestone silently loses the narrative).
    pub fn essence_append_timeline(
        &mut self,
        scope: EssenceScope,
        text: &str,
        refs: Option<Vec<String>>,
    ) -> Result<Ulid> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        Self::check_essence_append(text)?;
        if let Some(ref r) = refs {
            self.enforce_refs_ignore(r)?;
        }
        let clean = self.enforce_text_for_write(text, None)?;
        Self::check_essence_append(&clean)?;
        self.essence_append_with(scope, &clean, refs, None)
    }

    /// [`Mnemo::essence_append_timeline`] with a caller-supplied vector
    /// (see [`Mnemo::essence_add_with_vector`]).
    pub fn essence_append_timeline_with_vector(
        &mut self,
        scope: EssenceScope,
        text: &str,
        refs: Option<Vec<String>>,
        vector: Vec<f32>,
    ) -> Result<Ulid> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        Self::check_essence_append(text)?;
        if let Some(ref r) = refs {
            self.enforce_refs_ignore(r)?;
        }
        let clean = self.enforce_text_for_write(text, None)?;
        Self::check_essence_append(&clean)?;
        self.essence_append_with(scope, &clean, refs, Some(vector))
    }

    /// Validation shared by [`Mnemo::essence_append_timeline`] and
    /// `commit_deltas`.
    pub(super) fn check_essence_append(text: &str) -> Result<()> {
        if text.is_empty() {
            return Err(MnemoError::Invalid(
                "essence_append_timeline: text must not be empty".into(),
            ));
        }
        if text.len() > EssenceSection::Timeline.item_max_bytes() {
            return Err(MnemoError::Invalid(format!(
                "essence_append_timeline: entries must be <= {} bytes; got {}",
                EssenceSection::Timeline.item_max_bytes(),
                text.len()
            )));
        }
        Ok(())
    }

    /// Write half of `essence_append_timeline`, with an optional
    /// precomputed vector.
    pub(super) fn essence_append_with(
        &mut self,
        scope: EssenceScope,
        text: &str,
        refs: Option<Vec<String>>,
        vector: Option<Vec<f32>>,
    ) -> Result<Ulid> {
        let mem =
            self.build_essence_record(scope, EssenceSection::Timeline, text, refs, None, vector)?;
        self.put(mem)
    }

    /// Phase 12.7b: update an existing essence section item in place.
    /// Returns [`WriteOutcome::Updated`] / [`WriteOutcome::Unchanged`].
    /// Timeline entries are append-only — calling this on a timeline
    /// record is an error.
    pub fn essence_update(
        &mut self,
        id: &Ulid,
        text: &str,
        refs: Option<Vec<String>>,
    ) -> Result<WriteOutcome> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let existing = self.load_essence_record(id)?;
        let section = self.section_of(&existing)?;
        if section == EssenceSection::Timeline {
            return Err(MnemoError::Invalid(
                "essence_update: timeline entries are append-only; append a new one instead".into(),
            ));
        }
        if text.is_empty() {
            return Err(MnemoError::Invalid(
                "essence_update: text must not be empty".into(),
            ));
        }
        if let Some(ref r) = refs {
            self.enforce_refs_ignore(r)?;
        }
        let clean = self.enforce_text_for_write(text, None)?;
        if clean.len() > section.item_max_bytes() {
            return Err(MnemoError::Invalid(format!(
                "essence_update: '{}' items must be <= {} bytes; got {}",
                section.as_str(),
                section.item_max_bytes(),
                clean.len()
            )));
        }
        let mut patch = MemoryPatch {
            content: Some(clean),
            ..Default::default()
        };
        // We don't have a usable embedder-free path for an in-place
        // content update, so provide the same vector as the existing
        // record (the text-vector drift guard in `update` will accept
        // this).
        patch.vector = Some(existing.vector.clone());
        if let Some(r) = refs {
            let mut meta = Map::new();
            // Preserve the user-visible metadata (none for essence —
            // everything lives under `_mnemo.*`) and let `update`'s
            // metadata-replacement path keep the reserved keys.
            meta.insert(
                MNEMO_META_REFS.into(),
                Value::Array(r.into_iter().map(Value::String).collect()),
            );
            patch.metadata = Some(meta);
        }
        self.update_unchecked(id, patch)
    }

    /// Phase 12.7b: mark a section item as resolved (open → resolved
    /// transition). A new history entry lands on
    /// `_mnemo.status_history`. Idempotent — resolving a record that
    /// is already resolved is a no-op.
    pub fn essence_resolve(&mut self, id: &Ulid) -> Result<WriteOutcome> {
        self.essence_transition_status(id, essence_status::RESOLVED)
    }

    /// Phase 12.7b: soft-delete a section item, as [`Mnemo::delete`] does
    /// (space reclaimed by a later compact). Like `essence_update` and
    /// `essence_resolve`, it refuses a record that isn't an essence item
    /// (RB-014).
    pub fn essence_remove(&mut self, id: &Ulid) -> Result<()> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        self.load_essence_record(id)?;
        self.delete(id)
    }

    /// Phase 12.7b: deterministic, budgeted markdown render of the
    /// essence layer for a thread (or the project layer when
    /// `scope = EssenceScope::Project`). `max_bytes` caps the output;
    /// sections are emitted in the fixed [`EssenceSection::render_order`].
    /// When every item fits, every item is rendered (v0.20.2, G10).
    /// Otherwise each section gets a share of the budget (more for intent,
    /// conventions and decisions) plus whatever the sections before it
    /// left unused, and a section that's still cut ends with a
    /// `+N more (essence render --budget <bytes>)` line; the timeline's
    /// oldest entries fold into `+N earlier milestones`. Items in a section
    /// sort open before resolved, then by time, then by id, so two renders
    /// of the same brain are byte-identical.
    ///
    /// The render always ends with an archive pointer so the reader
    /// knows how to drill in deeper (`mnemo thread export …` or
    /// `recall --thread …`).
    pub fn essence(&mut self, scope: EssenceScope, max_bytes: usize) -> Result<String> {
        Ok(self
            .render_essence(scope, max_bytes, false, false, false)?
            .0)
    }

    /// v0.20.2 (G7): [`Mnemo::essence`] with each item's full id after its
    /// status (in the timeline, after its date), so a caller can
    /// `essence_update` or `essence_resolve` an item straight from the
    /// render. The continuation prelude is unchanged.
    pub fn essence_with_ids(&mut self, scope: EssenceScope, max_bytes: usize) -> Result<String> {
        Ok(self.render_essence(scope, max_bytes, true, false, false)?.0)
    }

    /// v0.24.0 (backlog 17): render essence with explicit control over showing
    /// item IDs and showing resolved items inline (`include_resolved = false`
    /// folds resolved items in each section into
    /// `- +N resolved (essence render --all)`).
    pub fn essence_render(
        &mut self,
        scope: EssenceScope,
        max_bytes: usize,
        ids: bool,
        include_resolved: bool,
    ) -> Result<String> {
        Ok(self
            .render_essence(scope, max_bytes, ids, false, include_resolved)?
            .0)
    }

    /// v0.20.2 (G2): a thread's own essence: the render of `thread`'s
    /// items, without the project items a thread render also shows (a
    /// caller that shows the project essence beside it would show them
    /// twice), with its continuation prelude. `None` when the thread has
    /// no items of its own and no prelude.
    pub fn essence_own(&mut self, thread: &str, max_bytes: usize) -> Result<Option<String>> {
        Ok(self.essence_own_checked(thread, max_bytes)?.map(|(s, _)| s))
    }

    /// v0.21.2 (REV-023.1): project-scope essence render when at least one
    /// visible project essence item exists, plus whether any item was cut to
    /// fit `max_bytes`.
    pub(crate) fn essence_project_checked(
        &mut self,
        max_bytes: usize,
    ) -> Result<Option<(String, bool)>> {
        let (out, items, cut) =
            self.render_essence(EssenceScope::Project, max_bytes, false, false, false)?;
        Ok((items > 0).then_some((out, cut)))
    }

    /// v0.21.2 (REV-023.1): [`Mnemo::essence_own`] plus whether any item was
    /// cut to fit `max_bytes`.
    pub(crate) fn essence_own_checked(
        &mut self,
        thread: &str,
        max_bytes: usize,
    ) -> Result<Option<(String, bool)>> {
        let (out, items, cut) = self.render_essence(
            EssenceScope::Thread(thread.into()),
            max_bytes,
            false,
            true,
            false,
        )?;
        Ok((items > 0).then_some((out, cut)))
    }

    /// v0.21.2 (REV-023.1): the most recently written/updated visible thread
    /// that has at least one thread-scope essence item authored by `agent`.
    /// Strictly read-only.
    pub fn latest_essence_thread(&mut self, agent: &str) -> Result<Option<String>> {
        let entries = self.essence_entries()?;
        let mut best: Option<((i64, u64, Ulid), String)> = None;
        for e in &entries {
            let m = self.read_memory(e)?;
            if m.metadata.get(MNEMO_META_KIND).and_then(Value::as_str)
                != Some(MNEMO_META_KIND_ESSENCE)
            {
                continue;
            }
            if !crate::memory::VisibilitySet::DEFAULT.shows(&m) {
                continue;
            }
            let Some(thread) = m.metadata.get(MNEMO_META_THREAD).and_then(Value::as_str) else {
                continue;
            };
            let author = m.metadata.get(MNEMO_META_AUTHOR).and_then(Value::as_str);
            let matches_agent = author == Some(agent) || (author.is_none() && m.agent_id == agent);
            if !matches_agent {
                continue;
            }
            let ts = m
                .metadata
                .get(MNEMO_META_UPDATED_AT)
                .and_then(Value::as_i64)
                .unwrap_or(m.created_at)
                .max(m.created_at);
            let hlc = m
                .metadata
                .get(crate::memory::MNEMO_META_HLC)
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let key = (ts, hlc, m.id);
            if best.as_ref().is_none_or(|(k, _)| key > *k) {
                best = Some((key, thread.to_string()));
            }
        }
        Ok(best.map(|(_, t)| t))
    }

    /// The render, how many items it had to show (its own sections' items,
    /// plus one for a continuation prelude), and whether any item was cut to
    /// fit `max_bytes`. `own_only` leaves the project items out of a thread
    /// render.
    fn render_essence(
        &mut self,
        scope: EssenceScope,
        max_bytes: usize,
        ids: bool,
        own_only: bool,
        include_resolved: bool,
    ) -> Result<(String, usize, bool)> {
        let max_bytes = if max_bytes == 0 {
            ESSENCE_DEFAULT_RENDER_BYTES
        } else {
            max_bytes
        };
        // Collect every live essence record for this scope.
        // R-004.2: only the essence items, from the handle caches.
        let entries = self.essence_entries()?;
        let now = memory::now_secs();
        let mut by_section: std::collections::BTreeMap<&'static str, Vec<Memory>> =
            std::collections::BTreeMap::new();
        for section in EssenceSection::render_order() {
            by_section.insert(section.as_str(), Vec::new());
        }
        for e in &entries {
            let m = self.read_memory(e)?;
            if m.metadata.get(MNEMO_META_KIND).and_then(|v| v.as_str())
                != Some(MNEMO_META_KIND_ESSENCE)
            {
                continue;
            }
            // Scope filter. Project-scope records are shown in every
            // thread's render (and in the project render); thread-scope
            // records only match when scope == same thread.
            let rec_thread = m.metadata.get(MNEMO_META_THREAD).and_then(|v| v.as_str());
            let matches_scope = match (&scope, rec_thread) {
                (EssenceScope::Project, None) => true,
                // Project-scope always shows, unless the caller asked for
                // the thread's own items.
                (EssenceScope::Thread(_), None) => !own_only,
                (EssenceScope::Thread(t), Some(rt)) => rt == t,
                (EssenceScope::Project, Some(_)) => false,
            };
            if !matches_scope {
                continue;
            }
            // 13a (13.5): the render shows public and team items.
            if !crate::memory::VisibilitySet::DEFAULT.shows(&m) {
                continue;
            }
            let section_str = m
                .metadata
                .get(MNEMO_META_SECTION)
                .and_then(|v| v.as_str())
                .unwrap_or("timeline");
            by_section
                .entry(
                    EssenceSection::parse(section_str)
                        .map(|s| s.as_str())
                        .unwrap_or("timeline"),
                )
                .or_default()
                .push(m);
        }

        // Sort each section's records:
        // - Decisions + Timeline: newest-first (by created_at desc).
        // - Everything else: sort open items before resolved, then
        //   newest-first. Cheap, deterministic.
        for (name, items) in by_section.iter_mut() {
            let newest_first = matches!(*name, "decisions" | "timeline");
            items.sort_by(|a, b| {
                let a_resolved = status_of(a) == Some(essence_status::RESOLVED);
                let b_resolved = status_of(b) == Some(essence_status::RESOLVED);
                match (a_resolved, b_resolved) {
                    (false, true) => std::cmp::Ordering::Less,
                    (true, false) => std::cmp::Ordering::Greater,
                    // v0.20.2 (G10): ties (the same second) by id, so two
                    // renders of the same brain are byte-identical.
                    _ => {
                        if newest_first {
                            (b.created_at, b.id).cmp(&(a.created_at, a.id))
                        } else {
                            (a.created_at, a.id).cmp(&(b.created_at, b.id))
                        }
                    }
                }
            });
        }

        let header_reserve = 256usize; // header + archive pointer
        let body_budget = max_bytes.saturating_sub(header_reserve);

        let mut out = String::with_capacity(max_bytes);
        let scope_label = match &scope {
            EssenceScope::Thread(t) => format!("thread `{t}`"),
            EssenceScope::Project => "project".to_string(),
        };
        out.push_str(&format!("# essence — {scope_label}\n\n"));

        // Phase 12.7c: continuation. If this is a thread render AND
        // the thread has a `_mnemo.continues` link, pull the prior
        // thread's open section items, its `next`, and its last-N
        // timeline entries in ahead of the new thread's own essence.
        let mut items: usize = by_section.values().map(Vec::len).sum();
        if let EssenceScope::Thread(new_id) = &scope {
            if let Some(prev_id) = self.predecessor_thread(new_id)? {
                let continuation = self
                    .render_continuation_prelude(&prev_id, max_bytes.saturating_sub(out.len()))?;
                if !continuation.is_empty() && out.len() + continuation.len() <= max_bytes {
                    out.push_str(&continuation);
                    items += 1;
                }
            }
        }

        // Archive pointer.
        let pointer = match &scope {
            EssenceScope::Thread(t) => format!(
                "> full history: `mnemo thread export <file> --thread {t}` or `recall --thread {t}`\n"
            ),
            EssenceScope::Project => String::from(
                "> full history: `mnemo thread export <file> --thread <id>` or `recall --thread <id>`\n",
            ),
        };
        // v0.20.2 (G10): the whole render first, with room for the pointer;
        // only when it doesn't fit do the sections get shares, so a render
        // within its budget never leaves an item out.
        let room = max_bytes.saturating_sub(pointer.len());
        let (whole, whole_cut) = render_sections(
            out.clone(),
            &by_section,
            None,
            room,
            now,
            ids,
            include_resolved,
        );
        let (mut out, cut) = if whole_cut {
            render_sections(
                out,
                &by_section,
                Some(body_budget),
                max_bytes,
                now,
                ids,
                include_resolved,
            )
        } else {
            (whole, false)
        };
        if out.len() + pointer.len() <= max_bytes {
            out.push_str(&pointer);
        }
        Ok((out, items, cut))
    }

    // --- essence internal helpers ----------------------------------

    /// Build an essence record. `vector` is a precomputed embedding (the
    /// 12.7d `commit_deltas` batch path); `None` embeds `text` with the
    /// registered embedder, or falls back to an axis-neutral unit vector
    /// when there is none. Essence records are read by `_mnemo.kind` and
    /// scope, not by similarity, so the fallback costs no retrieval
    /// quality; it only has to pass `put`'s non-zero guard.
    pub(super) fn build_essence_record(
        &self,
        scope: EssenceScope,
        section: EssenceSection,
        text: &str,
        refs: Option<Vec<String>>,
        status_at: Option<i64>,
        vector: Option<Vec<f32>>,
    ) -> Result<Memory> {
        let v = match (vector, self.embedder.as_ref()) {
            (Some(v), _) => v,
            // RB-035.3: v9 non-float handles store essence rows vectorless on
            // the shared sentinel slot, so don't invoke the embedder only to
            // discard its output in `put_checked`.
            (None, _) if self.is_v9() && !self.float_vectors() => self.sentinel_vector(),
            (None, Some(e)) => e.embed(&[text])?.pop().ok_or_else(|| {
                MnemoError::Invalid("essence: embedder returned no vector".into())
            })?,
            (None, None) => self.sentinel_vector(),
        };
        let mut m = Memory::new(text.to_string(), MemoryType::Semantic, v).with_importance(0.5);
        m.metadata.insert(
            MNEMO_META_KIND.into(),
            Value::String(MNEMO_META_KIND_ESSENCE.into()),
        );
        m.metadata.insert(
            MNEMO_META_SECTION.into(),
            Value::String(section.as_str().into()),
        );
        if let EssenceScope::Thread(t) = &scope {
            m.metadata
                .insert(MNEMO_META_THREAD.into(), Value::String(t.clone()));
        }
        if let Some(r) = refs {
            m.metadata.insert(
                MNEMO_META_REFS.into(),
                Value::Array(r.into_iter().map(Value::String).collect()),
            );
        }
        if let Some(at) = status_at {
            m.metadata.insert(
                MNEMO_META_STATUS.into(),
                Value::String(essence_status::OPEN.into()),
            );
            m.metadata.insert(
                MNEMO_META_STATUS_HISTORY.into(),
                Value::Array(vec![serde_json::json!({
                    "status": essence_status::OPEN,
                    "at": at,
                })]),
            );
        }
        Ok(m)
    }

    /// Axis-neutral unit vector (every component `1/sqrt(dims)`), used by
    /// essence records without an embedder and by thread-link markers.
    pub(super) fn sentinel_vector(&self) -> Vec<f32> {
        let dims = self.dimensions.max(1);
        vec![1.0 / (dims as f32).sqrt(); dims]
    }

    pub(super) fn load_essence_record(&mut self, id: &Ulid) -> Result<Memory> {
        let m = self.get(id)?;
        if m.metadata.get(MNEMO_META_KIND).and_then(|v| v.as_str()) != Some(MNEMO_META_KIND_ESSENCE)
        {
            return Err(MnemoError::Invalid(format!(
                "essence: record {id} is not an essence record (missing `_mnemo.kind = essence`)"
            )));
        }
        Ok(m)
    }

    pub(super) fn section_of(&self, m: &Memory) -> Result<EssenceSection> {
        let s = m
            .metadata
            .get(MNEMO_META_SECTION)
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                MnemoError::Invalid("essence: record missing `_mnemo.section`".into())
            })?;
        EssenceSection::parse(s)
            .ok_or_else(|| MnemoError::Invalid(format!("essence: unknown section '{s}' on record")))
    }

    pub(super) fn essence_transition_status(
        &mut self,
        id: &Ulid,
        to: &str,
    ) -> Result<WriteOutcome> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let existing = self.load_essence_record(id)?;
        let section = self.section_of(&existing)?;
        if !section.has_status_lifecycle() {
            return Err(MnemoError::Invalid(format!(
                "essence_transition: '{}' section has no status lifecycle",
                section.as_str()
            )));
        }
        let from = existing
            .metadata
            .get(MNEMO_META_STATUS)
            .and_then(|v| v.as_str())
            .unwrap_or(essence_status::OPEN);
        if from == to {
            return Ok(WriteOutcome::Unchanged);
        }
        let allowed = ESSENCE_TRANSITIONS
            .iter()
            .any(|(f, t)| *f == from && *t == to);
        if !allowed {
            return Err(MnemoError::Invalid(format!(
                "essence_transition: '{from}' → '{to}' is not a valid transition for essence"
            )));
        }
        // Mutate metadata in place and `put` back under the same id
        // so `_mnemo.updated_at` gets stamped and access stats are
        // preserved.
        let mut new = existing.clone();
        new.metadata
            .insert(MNEMO_META_STATUS.into(), Value::String(to.to_string()));
        let now = memory::now_secs();
        let history_entry = serde_json::json!({ "status": to, "at": now });
        let history = new
            .metadata
            .entry(MNEMO_META_STATUS_HISTORY.to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Value::Array(arr) = history {
            arr.push(history_entry);
        }
        new.metadata
            .insert(MNEMO_META_UPDATED_AT.into(), Value::Number(now.into()));
        new.id = existing.id;
        new.created_at = existing.created_at;
        self.put(new)?;
        Ok(WriteOutcome::Updated)
    }

    // --- Phase 12.7c: continuation + commit_deltas ------------------
}
