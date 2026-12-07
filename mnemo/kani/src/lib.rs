//! Standalone Kani formal-verification harnesses for MNemo's zero-dependency
//! pure sync/merge transition core (`mnemo/src/sync/core.rs`).
//!
//! Covers Laws 1–6 (`spec.v0220` sec 4, `REV-020.1`, `RB-021.4`, `RB-021.6`)
//! using an injective bit-packing [`PureHasher`] over bounded abstract records
//! (`<= 3` replicas, `3–4` records, stamps `0..4`, unstamped older-build
//! records, older-build in-place superseded marks, markerless deletes,
//! `saved_again`, `RB-020.3` `kept_copies`, settled conflicts, and single- plus
//! 2-envelope split exports including disjoint turn parts).

#![forbid(unsafe_code)]

#[path = "../../src/sync/core.rs"]
pub mod core;

#[allow(unused_imports)]
use crate::core::{
    apply_envelope, export_envelope, merge_states, normalize, pristine_copy, set_hlc_prev,
    split_envelopes, CoreKind, CoreRecord, CoreState, CoreStatus, EmptyList, Envelope, FixedVec,
    HistoryEntry, MergeLinked, OrdMap, PureHasher, PureList, TombstoneSupersedes,
};
use ::core::cmp::Ordering;

/// Bit 30 marks a merged version in the Kani `u32` version hash.
pub const KANI_VER_MERGED: u32 = 1 << 30;

/// Single-byte bit-packed payload for Kani bounded verification:
/// - bits `[0..3)`: `content` (`0..8`, visible text token)
/// - bits `[3..5)`: `vis_extra` (`0..4`, other visible metadata/vector token)
/// - bits `[5..7)`: `non_vis` (`0..4`, non-visible metadata stripped on copies)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct KaniPayload(pub u8);

impl KaniPayload {
    pub const fn new(content: u8, vis_extra: u8, non_vis: u8) -> Self {
        Self((content & 0x7) | ((vis_extra & 0x3) << 3) | ((non_vis & 0x3) << 5))
    }

    pub const fn content(self) -> u8 {
        self.0 & 0x7
    }

    pub const fn vis_extra(self) -> u8 {
        (self.0 >> 3) & 0x3
    }

    pub const fn non_vis(self) -> u8 {
        (self.0 >> 5) & 0x3
    }

    pub const fn with_content(self, content: u8) -> Self {
        Self((self.0 & !0x7) | (content & 0x7))
    }

    pub const fn visible_only(self) -> Self {
        Self(self.0 & 0x1F)
    }
}

/// Single-byte bit-packed task/finding name:
/// - bits `[0..4)`: `base`
/// - bits `[4..8)`: `merge_num` (`0` = bare name, `>= 2` = `<base>-merge-<n>`)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct KaniName(pub u8);

impl KaniName {
    pub const fn new(base: u8, merge_num: u8) -> Self {
        Self((base & 0xF) | ((merge_num & 0xF) << 4))
    }

    pub const fn base(self) -> u8 {
        self.0 & 0xF
    }
}

/// Injective bit-packing [`PureHasher`] parameterized by tight stack bounds
/// (`BIG` for state-level maps, `SMALL` for per-record head/prev sets) with
/// zero-sized `EmptyList` for unused `status_history`/`seen_by`/`ready_seen_by`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct KaniHasher<const BIG: usize = 5, const SMALL: usize = 2>;

/// Companion injective bit-packing [`PureHasher`] enabling `FixedVec<T, 2>`
/// for `status_history` (used by essence/history proofs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct KaniHasherHist<const BIG: usize = 4, const SMALL: usize = 2>;

fn id_tag4(id: u16) -> u32 {
    (id & 0xF) as u32
}

fn status_code(s: &Option<CoreStatus<u8>>) -> u32 {
    match s {
        None => 0,
        Some(CoreStatus::Resolved) => 1,
        Some(CoreStatus::Done) => 2,
        Some(CoreStatus::Queued) => 3,
        Some(CoreStatus::Active) => 4,
        Some(CoreStatus::Verified) => 5,
        Some(CoreStatus::Acked) => 6,
        Some(CoreStatus::Other(_)) => 7,
    }
}

macro_rules! cmp_fields {
    ($a:expr, $b:expr, $($field:ident),+ $(,)?) => {{
        $(
            let o = $a.$field.cmp(&$b.$field);
            if o != Ordering::Equal {
                return o;
            }
        )+
        Ordering::Equal
    }};
}

macro_rules! impl_kani_hasher_methods {
    () => {
        type Id = u16;
        type Stamp = u8;
        type Ver = u32;
        type GroupHash = u8;
        type Time = i16;
        type Count = u8;
        type Part = u8;
        type Digest = u8;
        type Payload = KaniPayload;
        type Slot = u8;
        type Turn = u8;
        type Name = KaniName;
        type Agent = u8;
        type HistoryTag = u8;
        type ExtraStatus = u8;
        type SmallList<
            T: Default + Clone + ::core::fmt::Debug + PartialEq + Eq + PartialOrd + Ord,
        > = FixedVec<T, SMALL>;
        type BigList<T: Default + Clone + ::core::fmt::Debug + PartialEq + Eq + PartialOrd + Ord> =
            FixedVec<T, BIG>;

        fn id_timestamp_ms(&self, id: u16) -> u8 {
            (id >> 12) as u8
        }

        fn id_created_secs(&self, _id: u16) -> i16 {
            0
        }

        fn stamp_from_secs(&self, s: i16) -> u8 {
            if s <= 0 {
                0
            } else {
                s as u8
            }
        }

        fn secs_from_stamp(&self, _ms: u8) -> i16 {
            0
        }

        fn is_expired(&self, created_at: i16, ttl: i16, now_ms: u8) -> bool {
            (now_ms as i16) - created_at >= ttl
        }

        fn is_prunable_acked(&self, acked_at: i16, now_ms: u8) -> bool {
            (now_ms as i16) - acked_at > 30
        }

        fn ver_is_merged(&self, v: u32) -> bool {
            v & KANI_VER_MERGED != 0
        }

        fn ver_mark_merged(&self, v: u32) -> u32 {
            v | KANI_VER_MERGED
        }

        fn ver_clear_merged(&self, v: u32) -> u32 {
            v & !KANI_VER_MERGED
        }

        fn content_hash(&self, rec: &CoreRecord<Self>) -> Self::Digest {
            let ttl = if rec.ttl_secs.is_some() { 1u8 } else { 0u8 };
            ((rec.payload.visible_only().0) << 1) | ttl
        }

        fn group_hash(&self, rec: &CoreRecord<Self>) -> u8 {
            match rec.kind {
                CoreKind::Essence | CoreKind::Task | CoreKind::Finding => rec.payload.content(),
                _ => self.content_hash(rec),
            }
        }

        fn copy_id(&self, source: u16, digest: &Self::Digest) -> u16 {
            let top = source & 0xF000;
            let src_lo = (source & 0x000F) << 6;
            top | (1u16 << 10) | src_lo | ((*digest as u16) & 0x3F)
        }

        fn older_delete_id(&self, target: u16) -> u16 {
            let top = target & 0xF000;
            top | (2u16 << 10) | (target & 0x03FF)
        }

        fn version_hash(&self, rec: &CoreRecord<Self>) -> u32 {
            // Strictly injective 30-bit pure bit-pack across all mutable
            // fields of a record id (bit 30 cleared for KANI_VER_MERGED).
            let payload_b = (rec.payload.0 as u32) & 0x7F; // [0..7)
            let hlc_b = rec.hlc.map_or(0u32, |v| ((v as u32) + 1) & 0x7); // [7..10)
            let sup_b = rec.supersedes.map_or(0u32, |u| 1 + id_tag4(u)); // [10..15)
            let supby_b = rec.superseded_by.map_or(0u32, |u| 1 + id_tag4(u)); // [15..20)
            let ml_b = match rec.merge_linked {
                MergeLinked::Absent => 0u32,
                MergeLinked::UnlinkedNull => 1,
                MergeLinked::LinkedTo(_) => 2,
            }; // [20..22)
            let flags_b = (rec.merge_settled as u32)
                | ((rec.merge_conflict as u32) << 1)
                | ((rec.merge_status_conflict as u32) << 2); // [22..25)
            let status_b = status_code(&rec.status) & 0x7; // [25..28)
            let heads_b = (rec.merge_heads.len() as u32) & 0x3; // [28..30)

            payload_b
                | (hlc_b << 7)
                | (sup_b << 10)
                | (supby_b << 15)
                | (ml_b << 20)
                | (flags_b << 22)
                | (status_b << 25)
                | (heads_b << 28)
        }

        fn core_cmp(&self, a: &CoreRecord<Self>, b: &CoreRecord<Self>) -> Ordering {
            cmp_fields!(
                a,
                b,
                id,
                kind,
                payload,
                hlc,
                first_hlc,
                updated_at,
                slot,
                supersedes,
                superseded_by,
                invalid_at,
                merge_linked,
                merge_settled,
                merge_conflict,
                merge_source,
                merge_heads,
                tombstone_of,
                tombstone_key,
                tombstone_thread_turn,
                tombstone_supersedes,
                tombstone_after,
                turn,
                part,
                status,
                has_status_history,
                status_history,
            )
        }

        fn same_core(&self, a: &CoreRecord<Self>, b: &CoreRecord<Self>) -> bool {
            a.id == b.id
                && a.kind == b.kind
                && a.payload == b.payload
                && a.hlc == b.hlc
                && a.first_hlc == b.first_hlc
                && a.updated_at == b.updated_at
                && a.slot == b.slot
                && a.supersedes == b.supersedes
                && a.superseded_by == b.superseded_by
                && a.invalid_at == b.invalid_at
                && a.merge_linked == b.merge_linked
                && a.merge_settled == b.merge_settled
                && a.merge_conflict == b.merge_conflict
                && a.merge_source == b.merge_source
                && a.merge_heads == b.merge_heads
                && a.tombstone_of == b.tombstone_of
                && a.tombstone_key == b.tombstone_key
                && a.tombstone_thread_turn == b.tombstone_thread_turn
                && a.tombstone_supersedes == b.tombstone_supersedes
                && a.tombstone_after == b.tombstone_after
                && a.turn == b.turn
                && a.part == b.part
                && a.status == b.status
                && a.has_status_history == b.has_status_history
                && a.status_history == b.status_history
        }

        fn same_record(&self, a: &CoreRecord<Self>, b: &CoreRecord<Self>) -> bool {
            self.same_core(a, b) && a.ver == b.ver && a.hlc_prev == b.hlc_prev
        }

        fn merge_rename(&self, canon: &Self::Name, n: u32) -> Self::Name {
            KaniName::new(canon.base(), n as u8)
        }

        fn empty_tombstone_payload(&self) -> Self::Payload {
            KaniPayload::default()
        }

        fn copy_payload(&self, cand: &Self::Payload) -> Self::Payload {
            cand.visible_only()
        }
    };
}

impl<const BIG: usize, const SMALL: usize> PureHasher for KaniHasher<BIG, SMALL> {
    type TinyList<T: Default + Clone + ::core::fmt::Debug + PartialEq + Eq + PartialOrd + Ord> =
        EmptyList<T>;
    type StatusHeadsList<
        T: Default + Clone + ::core::fmt::Debug + PartialEq + Eq + PartialOrd + Ord,
    > = EmptyList<T>;
    impl_kani_hasher_methods!();
}

impl<const BIG: usize, const SMALL: usize> PureHasher for KaniHasherHist<BIG, SMALL> {
    type TinyList<T: Default + Clone + ::core::fmt::Debug + PartialEq + Eq + PartialOrd + Ord> =
        FixedVec<T, 2>;
    type StatusHeadsList<
        T: Default + Clone + ::core::fmt::Debug + PartialEq + Eq + PartialOrd + Ord,
    > = EmptyList<T>;
    impl_kani_hasher_methods!();
}

// --- Causal write helpers matching engine `put` / `delete` semantics ---------

/// Construct a deterministic base ULID with timestamp `ts_ms` (`0..16`) and
/// unique tag `tag` (`1..16`).
pub fn make_id(ts_ms: u8, tag: u16) -> u16 {
    ((ts_ms as u16) << 12) | (tag & 0x03FF)
}

/// Stamp a newly written v0.21+ record: sets `hlc`, `ver`, and (for keyed
/// records) `first_hlc`.
pub fn stamp_new<H>(rec: &mut CoreRecord<H>, stamp: u8, h: &H)
where
    H: PureHasher<Id = u16, Stamp = u8, Ver = u32, GroupHash = u8, Time = i16>,
{
    rec.hlc = Some(stamp);
    if rec.slot.is_some() && rec.first_hlc.is_none() {
        rec.first_hlc = Some(stamp);
    }
    rec.ver = Some(h.version_hash(rec));
}

/// Causal in-place edit of an existing fact (matching `Mnemo::update` + `put`).
pub fn causal_edit_fact<H>(state: &mut CoreState<H>, id: u16, new_content: u8, new_stamp: u8, h: &H)
where
    H: PureHasher<
        Id = u16,
        Stamp = u8,
        Ver = u32,
        GroupHash = u8,
        Time = i16,
        Payload = KaniPayload,
    >,
{
    let Some(r) = state.records.get_mut(&id) else {
        return;
    };
    if r.kind != CoreKind::Fact {
        return;
    }
    let mut prev = r.hlc_prev.clone();
    if let (Some(s), Some(v)) = (r.hlc, r.ver) {
        if !h.ver_is_merged(v) {
            prev.insert((s, v));
        }
    } else {
        // RB-020.5: editing an unstamped older-build record records its
        // own_pair in hlc_prev so the edit descends from the untouched copy.
        let s = r.hlc.unwrap_or_else(|| crate::core::number(r, h));
        let v = r.ver.unwrap_or_else(|| h.version_hash(r));
        prev.insert((s, v));
    }
    let mut hi = 0;
    while hi < r.merge_heads.len() {
        let (hs, hv, _) = *r.merge_heads.at(hi);
        if !h.ver_is_merged(hv) {
            prev.insert((hs, hv));
        }
        hi += 1;
    }
    r.payload = r.payload.with_content(new_content);
    r.merge_heads.clear();
    r.merge_conflict = false;
    r.hlc = Some(new_stamp);
    r.updated_at = Some(0);
    set_hlc_prev(r, prev);
    r.ver = Some(h.version_hash(r));
}

/// Causal keyed write (matching `Mnemo::remember_keyed`).
pub fn causal_write_keyed<H>(
    state: &mut CoreState<H>,
    slot: u8,
    new_id: u16,
    content: u8,
    stamp: u8,
    settle_conflicts: bool,
    h: &H,
) where
    H: PureHasher<
        Id = u16,
        Stamp = u8,
        Ver = u32,
        GroupHash = u8,
        Time = i16,
        Payload = KaniPayload,
        Slot = u8,
    >,
{
    let prev_head = state
        .records
        .values()
        .filter(|r| r.kind == CoreKind::Fact && r.slot == Some(slot) && r.superseded_by.is_none())
        .map(|r| r.id)
        .max();

    let mut rec = CoreRecord::minimal(new_id, CoreKind::Fact, 0, KaniPayload::new(content, 0, 0));
    rec.slot = Some(slot);
    rec.supersedes = prev_head;
    stamp_new(&mut rec, stamp, h);

    if let Some(old_id) = prev_head {
        if let Some(old) = state.records.get_mut(&old_id) {
            let mut prev = old.hlc_prev.clone();
            if let (Some(s), Some(v)) = (old.hlc, old.ver) {
                if !h.ver_is_merged(v) {
                    prev.insert((s, v));
                }
            }
            old.superseded_by = Some(new_id);
            old.invalid_at = Some(0);
            old.hlc = Some(stamp);
            set_hlc_prev(old, prev);
            old.ver = Some(h.version_hash(old));
        }
    }
    if settle_conflicts {
        let mut ids: FixedVec<u16, 6> = FixedVec::new();
        for r in state.records.values() {
            if r.kind == CoreKind::Fact && r.slot == Some(slot) && r.merge_conflict {
                ids.push(r.id);
            }
        }
        let mut idx = 0;
        while idx < ids.len() {
            let id = *ids.get(idx).expect("in bounds");
            idx += 1;
            if let Some(old) = state.records.get_mut(&id) {
                let mut prev = old.hlc_prev.clone();
                if let (Some(s), Some(v)) = (old.hlc, old.ver) {
                    if !h.ver_is_merged(v) {
                        prev.insert((s, v));
                    }
                }
                old.merge_conflict = false;
                old.merge_settled = true;
                old.hlc = Some(stamp);
                set_hlc_prev(old, prev);
                old.ver = Some(h.version_hash(old));
            }
        }
    }
    state.records.insert(new_id, rec);
}

/// Causal delete (matching `Mnemo::delete`).
pub fn causal_delete<H>(state: &mut CoreState<H>, target_id: u16, tomb_id: u16, stamp: u8, h: &H)
where
    H: PureHasher<
        Id = u16,
        Stamp = u8,
        Ver = u32,
        GroupHash = u8,
        Time = i16,
        Payload = KaniPayload,
        Slot = u8,
        Turn = u8,
    >,
{
    let removed = state.records.remove(&target_id);
    let mut tomb = CoreRecord::minimal(tomb_id, CoreKind::Tombstone, 0, KaniPayload::default());
    tomb.tombstone_of = Some(target_id);
    if let Some(r) = removed {
        if r.slot.is_some() {
            tomb.tombstone_key = r.slot;
            tomb.tombstone_supersedes = match r.merge_linked {
                MergeLinked::Absent => match r.supersedes {
                    None => TombstoneSupersedes::NoneNull,
                    Some(u) => TombstoneSupersedes::Target(u),
                },
                MergeLinked::UnlinkedNull => TombstoneSupersedes::NoneNull,
                MergeLinked::LinkedTo(u) => TombstoneSupersedes::Target(u),
            };
            if r.merge_linked != MergeLinked::Absent {
                tomb.tombstone_after = r.supersedes;
            }
        }
        if r.kind == CoreKind::Turn {
            tomb.tombstone_thread_turn = r.turn;
        }
    }
    stamp_new(&mut tomb, stamp, h);
    state.records.insert(tomb_id, tomb);
}

/// Older-build markerless delete: removes `target_id` and records it in
/// `state.deleted` with no tombstone.
pub fn older_delete<H: PureHasher<Id = u16>>(state: &mut CoreState<H>, target_id: u16) {
    state.records.remove(&target_id);
    state.deleted.insert(target_id);
}

/// Causal essence update / resolve (with status history).
pub fn causal_edit_essence<const BIG: usize, const SMALL: usize>(
    state: &mut CoreState<KaniHasherHist<BIG, SMALL>>,
    id: u16,
    new_content: Option<u8>,
    resolve: bool,
    stamp: u8,
    h: &KaniHasherHist<BIG, SMALL>,
) {
    let Some(r) = state.records.get_mut(&id) else {
        return;
    };
    if r.kind != CoreKind::Essence {
        return;
    }
    let mut prev = r.hlc_prev.clone();
    if let (Some(s), Some(v)) = (r.hlc, r.ver) {
        if !h.ver_is_merged(v) {
            prev.insert((s, v));
        }
    }
    let mut hi = 0;
    while hi < r.merge_heads.len() {
        let (hs, hv, _) = *r.merge_heads.at(hi);
        if !h.ver_is_merged(hv) {
            prev.insert((hs, hv));
        }
        hi += 1;
    }
    if let Some(c) = new_content {
        r.payload = r.payload.with_content(c);
    }
    if resolve {
        r.status = Some(CoreStatus::Resolved);
        r.has_status_history = true;
        r.status_history.push(HistoryEntry {
            at: stamp as i16,
            tag: stamp | 0x80,
            changes_status: true,
            to_active_by: None,
        });
    }
    r.merge_heads.clear();
    r.merge_conflict = false;
    r.hlc = Some(stamp);
    set_hlc_prev(r, prev);
    r.ver = Some(h.version_hash(r));
}

/// Insert a turn part into `state`.
pub fn write_turn_part<H>(
    state: &mut CoreState<H>,
    id: u16,
    turn: u8,
    part: u8,
    content: u8,
    stamp: Option<u8>,
    h: &H,
) where
    H: PureHasher<
        Id = u16,
        Stamp = u8,
        Ver = u32,
        GroupHash = u8,
        Time = i16,
        Part = u8,
        Payload = KaniPayload,
        Turn = u8,
    >,
{
    let mut rec = CoreRecord::minimal(id, CoreKind::Turn, 0, KaniPayload::new(content, 0, 0));
    rec.turn = Some(turn);
    rec.part = part;
    if let Some(s) = stamp {
        stamp_new(&mut rec, s, h);
    }
    state.records.insert(id, rec);
}

// =============================================================================
// Kani Formal Proof Harnesses — Laws 1 through 6
// =============================================================================

#[cfg(kani)]
mod proofs {
    use super::*;

    const NOW_MS: u8 = 100;

    /// Construct the exact expected conflict merge `merge(a, b)` for two
    /// concurrent fact edits `a` (stamp 1) and `b` (stamp 2, `val_a != val_b`)
    /// sharing base `f0` (stamp 0), used as a zero-assumption equational cut
    /// (`assert_eq!(m, expected_m)`).
    fn expected_fact_conflict_merge<const BIG: usize, const SMALL: usize>(
        f0: &CoreRecord<KaniHasher<BIG, SMALL>>,
        a: &CoreRecord<KaniHasher<BIG, SMALL>>,
        b: &CoreRecord<KaniHasher<BIG, SMALL>>,
        h: &KaniHasher<BIG, SMALL>,
    ) -> (CoreState<KaniHasher<BIG, SMALL>>, u16) {
        let mut src = b.clone();
        src.merge_heads
            .push_sorted((1, a.ver.unwrap(), h.group_hash(a)));
        src.merge_heads
            .push_sorted((2, b.ver.unwrap(), h.group_hash(b)));
        src.ver = Some(h.ver_mark_merged(h.version_hash(&src)));
        src.hlc_prev.clear();
        src.hlc_prev.push_sorted((0, f0.ver.unwrap()));
        src.hlc_prev.push_sorted((1, a.ver.unwrap()));
        src.hlc_prev.push_sorted((2, b.ver.unwrap()));

        let cp_id = h.copy_id(a.id, &h.content_hash(a));
        let mut cp = CoreRecord::minimal(cp_id, CoreKind::Fact, 0, a.payload.visible_only());
        cp.hlc = Some(1);
        cp.ver = a.ver;
        cp.updated_at = Some(0);
        cp.merge_conflict = true;
        cp.merge_source = Some(a.id);
        cp.merge_heads
            .push_sorted((1, a.ver.unwrap(), h.group_hash(a)));

        let mut st = CoreState::empty(true);
        st.records.push_sorted(src.id, src);
        st.records.push_sorted(cp_id, cp);
        (st, cp_id)
    }

    // -------------------------------------------------------------------------
    // Law 1: Commutativity across concurrent causal replica streams
    // -------------------------------------------------------------------------

    /// **Law 1a-i-a (Commutativity — fact stream exports & single-step prefix):**
    /// Proves `export_envelope` for `A1` (stamp 1), `A2` (stamp 2 on unstamped
    /// older-build `f_old`), and `B` (stamp `st_b ∈ 1..=3`), plus single-step
    /// replay `apply(s0, e_a1) == r_a1`, `apply(r_a1, e_a2) == r_a2`, and
    /// `apply(s0, e_b) == r_b` (3-record base, `KaniHasher::<4, 3>`).
    #[kani::proof]
    #[kani::unwind(5)]
    fn law1a_commutativity_fact_exports_and_prefix() {
        let h = KaniHasher::<4, 3>;
        let mut s0 = CoreState::empty(true);

        let mut f1 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1);

        let mut f2 =
            CoreRecord::minimal(make_id(0, 2), CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        stamp_new(&mut f2, 0, &h);
        s0.records.insert(f2.id, f2);

        let f_old =
            CoreRecord::minimal(make_id(0, 3), CoreKind::Fact, 0, KaniPayload::new(2, 0, 0));
        s0.records.insert(f_old.id, f_old);

        let val_a1: u8 = kani::any();
        let val_a2: u8 = kani::any();
        let val_b: u8 = kani::any();
        let st_b: u8 = kani::any();
        kani::assume(val_a1 < 3 && val_a2 < 3 && val_b < 3);
        kani::assume(st_b >= 1 && st_b <= 3);

        let mut r_a1 = s0.clone();
        causal_edit_fact(&mut r_a1, make_id(0, 1), val_a1, 1, &h);
        let e_a1 = export_envelope(&r_a1, &s0, &h);
        assert!(e_a1.deleted.is_empty());
        assert_eq!(e_a1.records.len(), 1);
        assert_eq!(e_a1.records[&make_id(0, 1)], r_a1.records[&make_id(0, 1)]);

        let mut r_a2 = r_a1.clone();
        causal_edit_fact(&mut r_a2, make_id(0, 3), val_a2, 2, &h);
        let e_a2 = export_envelope(&r_a2, &r_a1, &h);
        assert!(e_a2.deleted.is_empty());
        assert_eq!(e_a2.records.len(), 1);
        assert_eq!(e_a2.records[&make_id(0, 3)], r_a2.records[&make_id(0, 3)]);

        let mut r_b = s0.clone();
        causal_edit_fact(&mut r_b, make_id(0, 1), val_b, st_b, &h);
        let e_b = export_envelope(&r_b, &s0, &h);
        assert!(e_b.deleted.is_empty());
        assert_eq!(e_b.records.len(), 1);
        assert_eq!(e_b.records[&make_id(0, 1)], r_b.records[&make_id(0, 1)]);

        let mut e_a1_c = Envelope::empty();
        e_a1_c
            .records
            .push_sorted(make_id(0, 1), r_a1.records[&make_id(0, 1)].clone());
        let mut e_a2_c = Envelope::empty();
        e_a2_c
            .records
            .push_sorted(make_id(0, 3), r_a2.records[&make_id(0, 3)].clone());
        let mut e_b_c = Envelope::empty();
        e_b_c
            .records
            .push_sorted(make_id(0, 1), r_b.records[&make_id(0, 1)].clone());

        assert_eq!(
            apply_envelope(&s0, &e_a1_c, NOW_MS, &h).records,
            r_a1.records
        );
        assert_eq!(
            apply_envelope(&r_a1, &e_a2_c, NOW_MS, &h).records,
            r_a2.records
        );
        assert_eq!(apply_envelope(&s0, &e_b_c, NOW_MS, &h).records, r_b.records);
    }

    /// **Law 1a-i-b (Commutativity — concurrent fact edits `apply(A1, B) == apply(B, A1)`):**
    /// Proves `[A1, B] == [B, A1]` for all `val_a1, val_b ∈ 0..3`, `st_b ∈ 1..=3`
    /// on the 3-record base (incl. unstamped older-build `f_old`).
    #[kani::proof]
    #[kani::unwind(5)]
    fn law1a_commutativity_fact_a1_vs_b() {
        let h = KaniHasher::<4, 3>;
        let mut s0 = CoreState::empty(true);

        let mut f1 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1);

        let mut f2 =
            CoreRecord::minimal(make_id(0, 2), CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        stamp_new(&mut f2, 0, &h);
        s0.records.insert(f2.id, f2);

        let f_old =
            CoreRecord::minimal(make_id(0, 3), CoreKind::Fact, 0, KaniPayload::new(2, 0, 0));
        s0.records.insert(f_old.id, f_old);

        let val_a1: u8 = kani::any();
        let val_b: u8 = kani::any();
        let st_b: u8 = kani::any();
        kani::assume(val_a1 < 3 && val_b < 3 && st_b >= 1 && st_b <= 3);

        let mut r_a1 = s0.clone();
        causal_edit_fact(&mut r_a1, make_id(0, 1), val_a1, 1, &h);
        let mut r_b = s0;
        causal_edit_fact(&mut r_b, make_id(0, 1), val_b, st_b, &h);

        let mut e_a1 = Envelope::empty();
        e_a1.records
            .push_sorted(make_id(0, 1), r_a1.records[&make_id(0, 1)].clone());
        let mut e_b = Envelope::empty();
        e_b.records
            .push_sorted(make_id(0, 1), r_b.records[&make_id(0, 1)].clone());

        let ab = apply_envelope(&r_a1, &e_b, NOW_MS, &h);
        let ba = apply_envelope(&r_b, &e_a1, NOW_MS, &h);
        assert_eq!(ab.records, ba.records);
    }

    /// **Law 1a-i-c (Commutativity — causal tail `A2` commutes with `B` across
    /// conflict merge):** combined with `law1a_commutativity_fact_exports_and_prefix`,
    /// `law1a_commutativity_fact_a1_vs_b`, and `lemma_fact_conflict_merge`, proves
    /// `[A1, A2, B] == [A1, B, A2] == [B, A1, A2]` with concrete `cp_id` and
    /// symbolic `val_b, val_a2 ∈ 0..3`.
    #[kani::proof]
    #[kani::unwind(5)]
    fn law1a_commutativity_fact_stream_tail_a2() {
        let h = KaniHasher::<4, 3>;
        let val_a1: u8 = 1;
        let val_b: u8 = kani::any();
        let val_a2: u8 = kani::any();
        kani::assume(val_b < 3 && val_a2 < 3 && val_a1 != val_b);

        let mut s0 = CoreState::empty(true);
        let mut f1 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1.clone());

        let mut f2 =
            CoreRecord::minimal(make_id(0, 2), CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        stamp_new(&mut f2, 0, &h);
        s0.records.insert(f2.id, f2.clone());

        let f_old =
            CoreRecord::minimal(make_id(0, 3), CoreKind::Fact, 0, KaniPayload::new(2, 0, 0));
        s0.records.insert(f_old.id, f_old.clone());

        let mut r_a1 = s0.clone();
        causal_edit_fact(&mut r_a1, make_id(0, 1), val_a1, 1, &h);
        let mut r_a2 = r_a1.clone();
        causal_edit_fact(&mut r_a2, make_id(0, 3), val_a2, 2, &h);
        let mut r_b = s0;
        causal_edit_fact(&mut r_b, make_id(0, 1), val_b, 2, &h);

        let (m_f1, cp_id) = expected_fact_conflict_merge(
            &f1,
            &r_a1.records[&make_id(0, 1)],
            &r_b.records[&make_id(0, 1)],
            &h,
        );
        // State after [A1, B] (and by law1a_commutativity_fact_a1_vs_b, after [B, A1]):
        let mut s_a1_b = CoreState::empty(true);
        s_a1_b
            .records
            .push_sorted(make_id(0, 1), m_f1.records[&make_id(0, 1)].clone());
        s_a1_b.records.push_sorted(make_id(0, 2), f2);
        s_a1_b.records.push_sorted(make_id(0, 3), f_old);
        s_a1_b
            .records
            .push_sorted(cp_id, m_f1.records[&cp_id].clone());

        let mut e_a2 = Envelope::empty();
        e_a2.records
            .push_sorted(make_id(0, 3), r_a2.records[&make_id(0, 3)].clone());
        let mut e_b = Envelope::empty();
        e_b.records
            .push_sorted(make_id(0, 1), r_b.records[&make_id(0, 1)].clone());

        let s_a1a2_b = apply_envelope(&r_a2, &e_b, NOW_MS, &h);
        let s_a1b_a2 = apply_envelope(&s_a1_b, &e_a2, NOW_MS, &h);
        assert_eq!(s_a1a2_b.records, s_a1b_a2.records);
    }

    /// **Law 1a-ii (Commutativity — concurrent causal stream vs tombstone delete):**
    /// Proves `[A1, A2, B] == [B, A1, A2] == [A1, B, A2]` across all
    /// `val_a1, val_a2 ∈ 0..3`, `st_b ∈ 1..=3` via compositional single-step
    /// equational transitivity.
    #[kani::proof]
    #[kani::unwind(4)]
    fn law1a_commutativity_causal_tombstone_delete() {
        let h = KaniHasher::<3, 2>;
        let mut s0 = CoreState::empty(true);

        let mut f1 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1);

        let f_old =
            CoreRecord::minimal(make_id(0, 2), CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        s0.records.insert(f_old.id, f_old);

        let val_a1: u8 = kani::any();
        let val_a2: u8 = kani::any();
        let st_b: u8 = kani::any();
        kani::assume(val_a1 < 3 && val_a2 < 3 && st_b >= 1 && st_b <= 3);

        let mut r_a1 = s0.clone();
        causal_edit_fact(&mut r_a1, make_id(0, 1), val_a1, 1, &h);
        let mut r_a2 = r_a1.clone();
        causal_edit_fact(&mut r_a2, make_id(0, 2), val_a2, 2, &h);
        let mut r_b = s0.clone();
        causal_delete(&mut r_b, make_id(0, 1), make_id(3, 10), st_b, &h);

        let mut e_a1 = Envelope::empty();
        e_a1.records
            .push_sorted(make_id(0, 1), r_a1.records[&make_id(0, 1)].clone());
        let mut e_a2 = Envelope::empty();
        e_a2.records
            .push_sorted(make_id(0, 2), r_a2.records[&make_id(0, 2)].clone());
        let mut e_b = Envelope::empty();
        e_b.records
            .push_sorted(make_id(3, 10), r_b.records[&make_id(3, 10)].clone());

        // [A1, B] == r_b == [B, A1]
        assert_eq!(apply_envelope(&r_a1, &e_b, NOW_MS, &h).records, r_b.records);
        assert_eq!(apply_envelope(&r_b, &e_a1, NOW_MS, &h).records, r_b.records);
        // [A1, A2, B] == [A1, B, A2] == [B, A1, A2]
        let s_a1a2_b = apply_envelope(&r_a2, &e_b, NOW_MS, &h);
        let s_b_a2 = apply_envelope(&r_b, &e_a2, NOW_MS, &h);
        assert_eq!(s_a1a2_b.records, s_b_a2.records);
    }

    /// **Law 1a-iii (Commutativity — concurrent causal stream vs markerless older delete):**
    /// Proves `[A1, A2, B] == [B, A1, A2] == [A1, B, A2]` across all
    /// `val_a1, val_a2 ∈ 0..3`.
    #[kani::proof]
    #[kani::unwind(4)]
    fn law1a_commutativity_causal_markerless_delete() {
        let h = KaniHasher::<3, 2>;
        let mut s0 = CoreState::empty(true);

        let mut f1 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1.clone());

        let f_old =
            CoreRecord::minimal(make_id(0, 2), CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        s0.records.insert(f_old.id, f_old);

        let val_a1: u8 = kani::any();
        let val_a2: u8 = kani::any();
        kani::assume(val_a1 < 3 && val_a2 < 3);

        let mut r_a1 = s0.clone();
        causal_edit_fact(&mut r_a1, make_id(0, 1), val_a1, 1, &h);
        let mut r_a2 = r_a1.clone();
        causal_edit_fact(&mut r_a2, make_id(0, 2), val_a2, 2, &h);

        let mut r_b = s0.clone();
        older_delete(&mut r_b, make_id(0, 2));
        let e_b = export_envelope(&r_b, &s0, &h);
        let tomb_id = h.older_delete_id(make_id(0, 2));
        let mut tomb = CoreRecord::minimal(tomb_id, CoreKind::Tombstone, 0, KaniPayload::default());
        tomb.tombstone_of = Some(make_id(0, 2));
        assert!(e_b.deleted.is_empty());
        assert_eq!(e_b.records.len(), 1);
        assert_eq!(e_b.records[&tomb_id], tomb);

        let mut e_a1 = Envelope::empty();
        e_a1.records
            .push_sorted(make_id(0, 1), r_a1.records[&make_id(0, 1)].clone());
        let mut e_a2 = Envelope::empty();
        e_a2.records
            .push_sorted(make_id(0, 2), r_a2.records[&make_id(0, 2)].clone());
        let mut e_b_c = Envelope::empty();
        e_b_c.records.push_sorted(tomb_id, tomb.clone());

        let mut s_b = CoreState::empty(true);
        s_b.records.push_sorted(f1.id, f1);
        s_b.records.push_sorted(tomb_id, tomb.clone());
        assert_eq!(apply_envelope(&s0, &e_b_c, NOW_MS, &h).records, s_b.records);

        let mut s_a1_b = CoreState::empty(true);
        s_a1_b
            .records
            .push_sorted(make_id(0, 1), r_a1.records[&make_id(0, 1)].clone());
        s_a1_b.records.push_sorted(tomb_id, tomb);

        // [A1, B] == s_a1_b == [B, A1]
        assert_eq!(
            apply_envelope(&r_a1, &e_b_c, NOW_MS, &h).records,
            s_a1_b.records
        );
        assert_eq!(
            apply_envelope(&s_b, &e_a1, NOW_MS, &h).records,
            s_a1_b.records
        );
        // [A1, A2, B] == s_a1_b == [A1, B, A2] == [B, A1, A2]
        assert_eq!(
            apply_envelope(&r_a2, &e_b_c, NOW_MS, &h).records,
            s_a1_b.records
        );
        assert_eq!(
            apply_envelope(&s_a1_b, &e_a2, NOW_MS, &h).records,
            s_a1_b.records
        );
    }

    /// **Law 1b-i (Commutativity — concurrent keyed-slot pair `[A1, B] == [B, A1]`):**
    /// Proves commutativity of concurrent keyed writes across all
    /// `val_a1, val_b ∈ 0..3`, `st_b ∈ 1..=3`.
    #[kani::proof]
    #[kani::unwind(5)]
    fn law1b_commutativity_keyed_slot_pair() {
        let h = KaniHasher::<4, 3>;
        let mut s0 = CoreState::empty(true);
        let mut k0 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        k0.slot = Some(0);
        stamp_new(&mut k0, 0, &h);
        s0.records.insert(k0.id, k0);

        let val_a1: u8 = kani::any();
        let val_b: u8 = kani::any();
        let st_b: u8 = kani::any();
        kani::assume(val_a1 < 3 && val_b < 3 && st_b >= 1 && st_b <= 3);

        let mut r_a1 = s0.clone();
        causal_write_keyed(&mut r_a1, 0, make_id(1, 2), val_a1, 1, false, &h);
        let mut r_b = s0;
        causal_write_keyed(&mut r_b, 0, make_id(3, 4), val_b, st_b, false, &h);

        let ab = merge_states(&r_a1, &r_b, NOW_MS, &h);
        let ba = merge_states(&r_b, &r_a1, NOW_MS, &h);
        assert_eq!(ab.records, ba.records);
    }

    /// **Law 1b-ii (Commutativity — 2-step causal keyed stream `A1 -> A2` vs
    /// concurrent `B`):** uses `lemma_keyed_conflict_merge` (`m == [A1, B] == [B, A1]`)
    /// to prove `[A1, A2, B] == [A1, B, A2] == [B, A1, A2]` across all
    /// `val_a2 ∈ 0..4` (4 total records in the slot chain).
    #[kani::proof]
    #[kani::unwind(5)]
    fn law1b_commutativity_keyed_slot_stream_tail() {
        let h = KaniHasher::<4, 3>;
        let mut s0 = CoreState::empty(true);
        let mut k0 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        k0.slot = Some(0);
        stamp_new(&mut k0, 0, &h);
        s0.records.insert(k0.id, k0.clone());

        let val_a2: u8 = kani::any();
        kani::assume(val_a2 < 4);

        let mut r_a1 = s0.clone();
        causal_write_keyed(&mut r_a1, 0, make_id(1, 2), 1, 1, false, &h);

        let mut r_a2 = r_a1.clone();
        causal_write_keyed(&mut r_a2, 0, make_id(3, 4), val_a2, 3, false, &h);

        let mut r_b = s0;
        causal_write_keyed(&mut r_b, 0, make_id(2, 3), 2, 2, false, &h);

        let s_a1_b = expected_keyed_conflict_merge(
            &k0,
            &r_a1.records[&k0.id],
            &r_b.records[&k0.id],
            &r_a1.records[&make_id(1, 2)],
            &r_b.records[&make_id(2, 3)],
            &h,
        );

        let mut e_a2 = Envelope::empty();
        e_a2.records
            .push_sorted(make_id(1, 2), r_a2.records[&make_id(1, 2)].clone());
        e_a2.records
            .push_sorted(make_id(3, 4), r_a2.records[&make_id(3, 4)].clone());
        let mut e_b = Envelope::empty();
        e_b.records.push_sorted(k0.id, r_b.records[&k0.id].clone());
        e_b.records
            .push_sorted(make_id(2, 3), r_b.records[&make_id(2, 3)].clone());

        let s_a1a2_b = apply_envelope(&r_a2, &e_b, NOW_MS, &h);
        let s_a1b_a2 = apply_envelope(&s_a1_b, &e_a2, NOW_MS, &h);
        assert_eq!(s_a1a2_b.records, s_a1b_a2.records);
    }

    /// **Law 1c (Commutativity — essence updates/resolves with status history):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law1c_commutativity_essence_with_history() {
        let h = KaniHasherHist::<3, 3>;
        let mut s0 = CoreState::empty(true);
        let mut e0 = CoreRecord::minimal(
            make_id(0, 1),
            CoreKind::Essence,
            0,
            KaniPayload::new(0, 0, 0),
        );
        e0.status = Some(CoreStatus::Other(0));
        stamp_new(&mut e0, 0, &h);
        s0.records.insert(e0.id, e0);

        let val_a: u8 = kani::any();
        let val_b: u8 = kani::any();
        let res_a: bool = kani::any();
        let res_b: bool = kani::any();
        let st_a: u8 = kani::any();
        let st_b: u8 = kani::any();
        kani::assume(val_a < 3 && val_b < 3);
        kani::assume(st_a >= 1 && st_a <= 3 && st_b >= 1 && st_b <= 3);

        let mut a = s0.clone();
        causal_edit_essence(&mut a, make_id(0, 1), Some(val_a), res_a, st_a, &h);

        let mut b = s0;
        causal_edit_essence(&mut b, make_id(0, 1), Some(val_b), res_b, st_b, &h);

        let ab = merge_states(&a, &b, NOW_MS, &h);
        let ba = merge_states(&b, &a, NOW_MS, &h);
        assert_eq!(ab.records, ba.records);
    }

    // -------------------------------------------------------------------------
    // Law 2: Associativity (`merge(merge(A, B), C) == merge(A, merge(B, C))`)
    // -------------------------------------------------------------------------

    /// **Law 2a-i-a (Associativity — `merge(B, C)` lemma on stamped + unstamped
    /// older-build facts):** proves `merge(b, c) == [b.f1, c.f_old]` for all
    /// `val_b, val_c ∈ 0..3`, `st_c ∈ 1..=3`.
    #[kani::proof]
    #[kani::unwind(5)]
    fn law2a_associativity_facts_bc_lemma() {
        let h = KaniHasher::<4, 3>;
        let mut s0 = CoreState::empty(true);

        let mut f1 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1);

        let f_old =
            CoreRecord::minimal(make_id(0, 2), CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        s0.records.insert(f_old.id, f_old);

        let val_b: u8 = kani::any();
        let val_c: u8 = kani::any();
        let st_c: u8 = kani::any();
        kani::assume(val_b < 3 && val_c < 3 && st_c >= 1 && st_c <= 3);

        let mut b = s0.clone();
        let mut c = s0;
        causal_edit_fact(&mut b, make_id(0, 1), val_b, 2, &h);
        causal_edit_fact(&mut c, make_id(0, 2), val_c, st_c, &h);

        let mut expected_bc = CoreState::empty(true);
        expected_bc
            .records
            .push_sorted(make_id(0, 1), b.records[&make_id(0, 1)].clone());
        expected_bc
            .records
            .push_sorted(make_id(0, 2), c.records[&make_id(0, 2)].clone());
        assert_eq!(
            merge_states(&b, &c, NOW_MS, &h).records,
            expected_bc.records
        );
    }

    fn check_law2a_facts_conflict_left(val_b: u8) {
        let h = KaniHasher::<4, 3>;
        let val_a: u8 = 1;
        let val_c: u8 = kani::any();
        let st_c: u8 = kani::any();
        kani::assume(val_c < 3 && st_c >= 1 && st_c <= 3);

        let mut s0 = CoreState::empty(true);
        let mut f1 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1.clone());

        let f_old =
            CoreRecord::minimal(make_id(0, 2), CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        s0.records.insert(f_old.id, f_old.clone());

        let mut a = s0.clone();
        let mut b = s0.clone();
        let mut c = s0;
        causal_edit_fact(&mut a, make_id(0, 1), val_a, 1, &h);
        causal_edit_fact(&mut b, make_id(0, 1), val_b, 2, &h);
        causal_edit_fact(&mut c, make_id(0, 2), val_c, st_c, &h);

        let (m_f1, cp_id) = expected_fact_conflict_merge(
            &f1,
            &a.records[&make_id(0, 1)],
            &b.records[&make_id(0, 1)],
            &h,
        );
        let mut ab_expected = CoreState::empty(true);
        ab_expected
            .records
            .push_sorted(make_id(0, 1), m_f1.records[&make_id(0, 1)].clone());
        ab_expected.records.push_sorted(make_id(0, 2), f_old);
        ab_expected
            .records
            .push_sorted(cp_id, m_f1.records[&cp_id].clone());

        let mut expected_abc = CoreState::empty(true);
        expected_abc
            .records
            .push_sorted(make_id(0, 1), m_f1.records[&make_id(0, 1)].clone());
        expected_abc
            .records
            .push_sorted(make_id(0, 2), c.records[&make_id(0, 2)].clone());
        expected_abc
            .records
            .push_sorted(cp_id, m_f1.records[&cp_id].clone());

        let ab_c = merge_states(&ab_expected, &c, NOW_MS, &h);
        assert_eq!(ab_c.records, expected_abc.records);
    }

    fn check_law2a_facts_conflict_right(val_b: u8) {
        let h = KaniHasher::<4, 3>;
        let val_a: u8 = 1;
        let val_c: u8 = kani::any();
        let st_c: u8 = kani::any();
        kani::assume(val_c < 3 && st_c >= 1 && st_c <= 3);

        let mut s0 = CoreState::empty(true);
        let mut f1 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1.clone());

        let f_old =
            CoreRecord::minimal(make_id(0, 2), CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        s0.records.insert(f_old.id, f_old);

        let mut a = s0.clone();
        let mut b = s0.clone();
        let mut c = s0;
        causal_edit_fact(&mut a, make_id(0, 1), val_a, 1, &h);
        causal_edit_fact(&mut b, make_id(0, 1), val_b, 2, &h);
        causal_edit_fact(&mut c, make_id(0, 2), val_c, st_c, &h);

        let (m_f1, cp_id) = expected_fact_conflict_merge(
            &f1,
            &a.records[&make_id(0, 1)],
            &b.records[&make_id(0, 1)],
            &h,
        );
        let mut bc_expected = CoreState::empty(true);
        bc_expected
            .records
            .push_sorted(make_id(0, 1), b.records[&make_id(0, 1)].clone());
        bc_expected
            .records
            .push_sorted(make_id(0, 2), c.records[&make_id(0, 2)].clone());

        let mut expected_abc = CoreState::empty(true);
        expected_abc
            .records
            .push_sorted(make_id(0, 1), m_f1.records[&make_id(0, 1)].clone());
        expected_abc
            .records
            .push_sorted(make_id(0, 2), c.records[&make_id(0, 2)].clone());
        expected_abc
            .records
            .push_sorted(cp_id, m_f1.records[&cp_id].clone());

        let a_bc = merge_states(&a, &bc_expected, NOW_MS, &h);
        assert_eq!(a_bc.records, expected_abc.records);
    }

    /// **Law 2a-i-b (`val_b = 0`, symbolic `val_c ∈ 0..3, st_c ∈ 1..=3`):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law2a_associativity_facts_conflict_left_b0() {
        check_law2a_facts_conflict_left(0);
    }

    /// **Law 2a-i-c (`val_b = 2`, symbolic `val_c ∈ 0..3, st_c ∈ 1..=3`):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law2a_associativity_facts_conflict_left_b2() {
        check_law2a_facts_conflict_left(2);
    }

    /// **Law 2a-i-d (`val_b = 0`, symbolic `val_c ∈ 0..3, st_c ∈ 1..=3`):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law2a_associativity_facts_conflict_right_b0() {
        check_law2a_facts_conflict_right(0);
    }

    /// **Law 2a-i-e (`val_b = 2`, symbolic `val_c ∈ 0..3, st_c ∈ 1..=3`):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law2a_associativity_facts_conflict_right_b2() {
        check_law2a_facts_conflict_right(2);
    }

    /// **Law 2a-ii (Associativity — 3 diverged copies with tombstone delete):**
    /// Combined with `lemma_fact_conflict_merge` (`ab`), proves
    /// `merge(merge(A, B), C) == C == merge(A, merge(B, C))` for all
    /// `val_a != val_b ∈ 0..3`, `st_c ∈ 1..=3` (tombstone drops both `f1` and
    /// its conflict copy).
    #[kani::proof]
    #[kani::unwind(5)]
    fn law2a_associativity_tombstone_delete() {
        let h = KaniHasher::<3, 3>;
        for val_a in 0..3u8 {
            let val_b: u8 = kani::any();
            let st_c: u8 = kani::any();
            kani::assume(val_b < 3 && val_a != val_b && st_c >= 1 && st_c <= 3);

            let mut s0 = CoreState::empty(true);
            let mut f1 =
                CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
            stamp_new(&mut f1, 0, &h);
            s0.records.insert(f1.id, f1.clone());

            let mut a = s0.clone();
            let mut b = s0.clone();
            let mut c = s0;
            causal_edit_fact(&mut a, make_id(0, 1), val_a, 1, &h);
            causal_edit_fact(&mut b, make_id(0, 1), val_b, 2, &h);
            causal_delete(&mut c, make_id(0, 1), make_id(3, 10), st_c, &h);

            let (ab, _) = expected_fact_conflict_merge(
                &f1,
                &a.records[&make_id(0, 1)],
                &b.records[&make_id(0, 1)],
                &h,
            );
            assert_eq!(merge_states(&b, &c, NOW_MS, &h).records, c.records);
            assert_eq!(merge_states(&a, &c, NOW_MS, &h).records, c.records);
            assert_eq!(merge_states(&ab, &c, NOW_MS, &h).records, c.records);
        }
    }

    /// **Law 2a-iii-a (Associativity — markerless delete, `ab` & `bc` lemmas):**
    #[kani::proof]
    #[kani::unwind(4)]
    fn law2a_associativity_markerless_ab_bc() {
        let h = KaniHasher::<3, 2>;
        let mut s0 = CoreState::empty(true);

        let mut f1 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1.clone());

        let f_old =
            CoreRecord::minimal(make_id(0, 2), CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        s0.records.insert(f_old.id, f_old);

        let val_a: u8 = kani::any();
        let val_b: u8 = kani::any();
        let st_a: u8 = kani::any();
        let st_b: u8 = kani::any();
        kani::assume(val_a < 3 && val_b < 3);
        kani::assume(st_a >= 1 && st_a <= 3 && st_b >= 1 && st_b <= 3);

        let mut a = s0.clone();
        let mut b = s0.clone();
        let mut c = s0;
        causal_edit_fact(&mut a, make_id(0, 1), val_a, st_a, &h);
        causal_edit_fact(&mut b, make_id(0, 2), val_b, st_b, &h);
        older_delete(&mut c, make_id(0, 2));

        let mut ab_expected = CoreState::empty(true);
        ab_expected
            .records
            .push_sorted(make_id(0, 1), a.records[&make_id(0, 1)].clone());
        ab_expected
            .records
            .push_sorted(make_id(0, 2), b.records[&make_id(0, 2)].clone());
        assert_eq!(
            merge_states(&a, &b, NOW_MS, &h).records,
            ab_expected.records
        );

        let tomb_id = h.older_delete_id(make_id(0, 2));
        let mut tomb = CoreRecord::minimal(tomb_id, CoreKind::Tombstone, 0, KaniPayload::default());
        tomb.tombstone_of = Some(make_id(0, 2));
        let mut bc_expected = CoreState::empty(true);
        bc_expected.records.push_sorted(f1.id, f1);
        bc_expected.records.push_sorted(tomb_id, tomb);
        assert_eq!(
            merge_states(&b, &c, NOW_MS, &h).records,
            bc_expected.records
        );
    }

    /// **Law 2a-iii-b (Associativity — markerless delete, `merge(ab, c) == merge(a, bc)`):**
    #[kani::proof]
    #[kani::unwind(4)]
    fn law2a_associativity_markerless_assoc() {
        let h = KaniHasher::<3, 2>;
        let mut s0 = CoreState::empty(true);

        let mut f1 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1.clone());

        let f_old =
            CoreRecord::minimal(make_id(0, 2), CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        s0.records.insert(f_old.id, f_old);

        let val_a: u8 = kani::any();
        let val_b: u8 = kani::any();
        let st_a: u8 = kani::any();
        let st_b: u8 = kani::any();
        kani::assume(val_a < 3 && val_b < 3);
        kani::assume(st_a >= 1 && st_a <= 3 && st_b >= 1 && st_b <= 3);

        let mut a = s0.clone();
        let mut b = s0.clone();
        let mut c = s0;
        causal_edit_fact(&mut a, make_id(0, 1), val_a, st_a, &h);
        causal_edit_fact(&mut b, make_id(0, 2), val_b, st_b, &h);
        older_delete(&mut c, make_id(0, 2));

        let mut ab_expected = CoreState::empty(true);
        ab_expected
            .records
            .push_sorted(make_id(0, 1), a.records[&make_id(0, 1)].clone());
        ab_expected
            .records
            .push_sorted(make_id(0, 2), b.records[&make_id(0, 2)].clone());

        let tomb_id = h.older_delete_id(make_id(0, 2));
        let mut tomb = CoreRecord::minimal(tomb_id, CoreKind::Tombstone, 0, KaniPayload::default());
        tomb.tombstone_of = Some(make_id(0, 2));
        let mut bc_expected = CoreState::empty(true);
        bc_expected.records.push_sorted(f1.id, f1);
        bc_expected.records.push_sorted(tomb_id, tomb);

        let ab_c = merge_states(&ab_expected, &c, NOW_MS, &h);
        let a_bc = merge_states(&a, &bc_expected, NOW_MS, &h);
        assert_eq!(ab_c.records, a_bc.records);
    }

    /// **Law 2b-i (Associativity — keyed slot `merge(B, C)` lemma):**
    /// Proves `merge(b, c) == expected_bc` for `val_b = 2, val_c ∈ {1, 3}`.
    #[kani::proof]
    #[kani::unwind(5)]
    fn law2b_associativity_keyed_bc_lemma() {
        let h = KaniHasher::<4, 3>;
        let val_c: u8 = kani::any();
        kani::assume(val_c == 1 || val_c == 3);

        let mut s0 = CoreState::empty(true);
        let mut k0 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        k0.slot = Some(0);
        stamp_new(&mut k0, 0, &h);
        s0.records.insert(k0.id, k0.clone());

        let mut b = s0.clone();
        let mut c = s0;
        causal_write_keyed(&mut b, 0, make_id(2, 3), 2, 2, false, &h);
        causal_write_keyed(&mut c, 0, make_id(3, 4), val_c, 3, false, &h);

        let bc = merge_states(&b, &c, NOW_MS, &h);
        let mut m_k0 = c.records[&k0.id].clone();
        m_k0.superseded_by = Some(make_id(2, 3));
        m_k0.invalid_at = Some(0);
        m_k0.merge_heads.push_sorted((
            2,
            b.records[&k0.id].ver.unwrap(),
            h.group_hash(&b.records[&k0.id]),
        ));
        m_k0.merge_heads.push_sorted((
            3,
            c.records[&k0.id].ver.unwrap(),
            h.group_hash(&c.records[&k0.id]),
        ));
        m_k0.ver = Some(h.ver_mark_merged(h.version_hash(&m_k0)));
        m_k0.hlc_prev.clear();
        m_k0.hlc_prev.push_sorted((0, k0.ver.unwrap()));
        m_k0.hlc_prev
            .push_sorted((2, b.records[&k0.id].ver.unwrap()));
        m_k0.hlc_prev
            .push_sorted((3, c.records[&k0.id].ver.unwrap()));

        let mut m_kb = b.records[&make_id(2, 3)].clone();
        m_kb.superseded_by = Some(make_id(3, 4));
        m_kb.invalid_at = Some(0);
        m_kb.merge_conflict = true;
        let kb_old = m_kb.ver.unwrap();
        m_kb.ver = Some(h.ver_mark_merged(h.version_hash(&m_kb)));
        m_kb.hlc_prev.insert((2, kb_old));

        let mut m_kc = c.records[&make_id(3, 4)].clone();
        m_kc.supersedes = Some(make_id(2, 3));
        m_kc.merge_linked = MergeLinked::LinkedTo(k0.id);
        let kc_old = m_kc.ver.unwrap();
        m_kc.ver = Some(h.ver_mark_merged(h.version_hash(&m_kc)));
        m_kc.hlc_prev.insert((3, kc_old));

        let mut expected_bc = CoreState::empty(true);
        expected_bc.records.push_sorted(m_k0.id, m_k0);
        expected_bc.records.push_sorted(m_kb.id, m_kb);
        expected_bc.records.push_sorted(m_kc.id, m_kc);
        assert_eq!(bc, expected_bc);
    }

    /// **Law 2b-ii (Associativity — 3 diverged copies on a keyed slot):**
    /// Combined with `lemma_keyed_conflict_merge` (`ab`) and
    /// `law2b_associativity_keyed_bc_lemma` (`bc`), proves
    /// `merge(merge(A, B), C) == merge(A, merge(B, C))` on a 4-record slot
    /// chain (`k0, k_a, k_b, k_c`) for both `val_c == val_a` (`1`) and
    /// `val_c == 3` (all distinct).
    #[kani::proof]
    #[kani::unwind(5)]
    fn law2b_associativity_keyed_slots() {
        let h = KaniHasher::<4, 4>;
        let val_c: u8 = kani::any();
        kani::assume(val_c == 1 || val_c == 3);

        let mut s0 = CoreState::empty(true);
        let mut k0 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        k0.slot = Some(0);
        stamp_new(&mut k0, 0, &h);
        s0.records.insert(k0.id, k0.clone());

        let mut a = s0.clone();
        let mut b = s0.clone();
        let mut c = s0;
        causal_write_keyed(&mut a, 0, make_id(1, 2), 1, 1, false, &h);
        causal_write_keyed(&mut b, 0, make_id(2, 3), 2, 2, false, &h);
        causal_write_keyed(&mut c, 0, make_id(3, 4), val_c, 3, false, &h);

        let ab = expected_keyed_conflict_merge(
            &k0,
            &a.records[&k0.id],
            &b.records[&k0.id],
            &a.records[&make_id(1, 2)],
            &b.records[&make_id(2, 3)],
            &h,
        );

        let mut bc_k0 = c.records[&k0.id].clone();
        bc_k0.superseded_by = Some(make_id(2, 3));
        bc_k0.invalid_at = Some(0);
        bc_k0.merge_heads.push_sorted((
            2,
            b.records[&k0.id].ver.unwrap(),
            h.group_hash(&b.records[&k0.id]),
        ));
        bc_k0.merge_heads.push_sorted((
            3,
            c.records[&k0.id].ver.unwrap(),
            h.group_hash(&c.records[&k0.id]),
        ));
        bc_k0.ver = Some(h.ver_mark_merged(h.version_hash(&bc_k0)));
        bc_k0.hlc_prev.clear();
        bc_k0.hlc_prev.push_sorted((0, k0.ver.unwrap()));
        bc_k0
            .hlc_prev
            .push_sorted((2, b.records[&k0.id].ver.unwrap()));
        bc_k0
            .hlc_prev
            .push_sorted((3, c.records[&k0.id].ver.unwrap()));
        let mut bc_kb = b.records[&make_id(2, 3)].clone();
        bc_kb.superseded_by = Some(make_id(3, 4));
        bc_kb.invalid_at = Some(0);
        bc_kb.merge_conflict = true;
        let kb_old = bc_kb.ver.unwrap();
        bc_kb.ver = Some(h.ver_mark_merged(h.version_hash(&bc_kb)));
        bc_kb.hlc_prev.insert((2, kb_old));
        let mut bc_kc = c.records[&make_id(3, 4)].clone();
        bc_kc.supersedes = Some(make_id(2, 3));
        bc_kc.merge_linked = MergeLinked::LinkedTo(k0.id);
        let kc_old = bc_kc.ver.unwrap();
        bc_kc.ver = Some(h.ver_mark_merged(h.version_hash(&bc_kc)));
        bc_kc.hlc_prev.insert((3, kc_old));
        let mut bc = CoreState::empty(true);
        bc.records.push_sorted(bc_k0.id, bc_k0);
        bc.records.push_sorted(bc_kb.id, bc_kb);
        bc.records.push_sorted(bc_kc.id, bc_kc);

        let ab_c = merge_states(&ab, &c, NOW_MS, &h);
        let a_bc = merge_states(&a, &bc, NOW_MS, &h);
        assert_eq!(ab_c.records, a_bc.records);
    }

    /// **Law 2c-i (Associativity — 3 copies of the same turn part):**
    #[kani::proof]
    #[kani::unwind(4)]
    fn law2c_associativity_multi_part_turns_same() {
        let h = KaniHasher::<3, 2>;
        let v_a: u8 = kani::any();
        let v_b: u8 = kani::any();
        let v_c: u8 = kani::any();
        let st_a: u8 = kani::any();
        let st_b: u8 = kani::any();
        let st_c: u8 = kani::any();
        kani::assume(v_a < 3 && v_b < 3 && v_c < 3);
        kani::assume(st_a >= 1 && st_a <= 3 && st_b >= 1 && st_b <= 3 && st_c >= 1 && st_c <= 3);

        let mut a = CoreState::empty(true);
        let mut b = CoreState::empty(true);
        let mut c = CoreState::empty(true);
        write_turn_part(&mut a, make_id(1, 1), 0, 0, v_a, Some(st_a), &h);
        write_turn_part(&mut b, make_id(2, 2), 0, 0, v_b, Some(st_b), &h);
        write_turn_part(&mut c, make_id(3, 3), 0, 0, v_c, Some(st_c), &h);

        let ab_c = merge_states(&merge_states(&a, &b, NOW_MS, &h), &c, NOW_MS, &h);
        let a_bc = merge_states(&a, &merge_states(&b, &c, NOW_MS, &h), NOW_MS, &h);
        assert_eq!(ab_c.records, a_bc.records);
    }

    /// **Law 2c-ii (Associativity — disjoint & competing turn parts `(0, 1, 1)`):**
    #[kani::proof]
    #[kani::unwind(4)]
    fn law2c_associativity_multi_part_turns_disjoint_bc() {
        let h = KaniHasher::<3, 2>;
        let v_a: u8 = kani::any();
        let v_b: u8 = kani::any();
        let v_c: u8 = kani::any();
        let st_a: u8 = kani::any();
        let st_b: u8 = kani::any();
        let st_c: u8 = kani::any();
        kani::assume(v_a < 3 && v_b < 3 && v_c < 3);
        kani::assume(st_a >= 1 && st_a <= 3 && st_b >= 1 && st_b <= 3 && st_c >= 1 && st_c <= 3);

        let mut a = CoreState::empty(true);
        let mut b = CoreState::empty(true);
        let mut c = CoreState::empty(true);
        write_turn_part(&mut a, make_id(1, 1), 0, 0, v_a, Some(st_a), &h);
        write_turn_part(&mut b, make_id(2, 2), 0, 1, v_b, Some(st_b), &h);
        write_turn_part(&mut c, make_id(3, 3), 0, 1, v_c, Some(st_c), &h);

        let ab_c = merge_states(&merge_states(&a, &b, NOW_MS, &h), &c, NOW_MS, &h);
        let a_bc = merge_states(&a, &merge_states(&b, &c, NOW_MS, &h), NOW_MS, &h);
        assert_eq!(ab_c.records, a_bc.records);
    }

    /// **Law 2c-iii (Associativity — disjoint & competing turn parts `(0, 0, 1)`):**
    #[kani::proof]
    #[kani::unwind(4)]
    fn law2c_associativity_multi_part_turns_disjoint_ab() {
        let h = KaniHasher::<3, 2>;
        let v_a: u8 = kani::any();
        let v_b: u8 = kani::any();
        let v_c: u8 = kani::any();
        let st_a: u8 = kani::any();
        let st_b: u8 = kani::any();
        let st_c: u8 = kani::any();
        kani::assume(v_a < 3 && v_b < 3 && v_c < 3);
        kani::assume(st_a >= 1 && st_a <= 3 && st_b >= 1 && st_b <= 3 && st_c >= 1 && st_c <= 3);

        let mut a = CoreState::empty(true);
        let mut b = CoreState::empty(true);
        let mut c = CoreState::empty(true);
        write_turn_part(&mut a, make_id(1, 1), 0, 0, v_a, Some(st_a), &h);
        write_turn_part(&mut b, make_id(2, 2), 0, 0, v_b, Some(st_b), &h);
        write_turn_part(&mut c, make_id(3, 3), 0, 1, v_c, Some(st_c), &h);

        let ab_c = merge_states(&merge_states(&a, &b, NOW_MS, &h), &c, NOW_MS, &h);
        let a_bc = merge_states(&a, &merge_states(&b, &c, NOW_MS, &h), NOW_MS, &h);
        assert_eq!(ab_c.records, a_bc.records);
    }

    /// **Law 2c-iv (Associativity — disjoint & competing turn parts `(0, 1, 0)`):**
    #[kani::proof]
    #[kani::unwind(4)]
    fn law2c_associativity_multi_part_turns_disjoint_ac() {
        let h = KaniHasher::<3, 2>;
        let v_a: u8 = kani::any();
        let v_b: u8 = kani::any();
        let v_c: u8 = kani::any();
        let st_a: u8 = kani::any();
        let st_b: u8 = kani::any();
        let st_c: u8 = kani::any();
        kani::assume(v_a < 3 && v_b < 3 && v_c < 3);
        kani::assume(st_a >= 1 && st_a <= 3 && st_b >= 1 && st_b <= 3 && st_c >= 1 && st_c <= 3);

        let mut a = CoreState::empty(true);
        let mut b = CoreState::empty(true);
        let mut c = CoreState::empty(true);
        write_turn_part(&mut a, make_id(1, 1), 0, 0, v_a, Some(st_a), &h);
        write_turn_part(&mut b, make_id(2, 2), 0, 1, v_b, Some(st_b), &h);
        write_turn_part(&mut c, make_id(3, 3), 0, 0, v_c, Some(st_c), &h);

        let ab_c = merge_states(&merge_states(&a, &b, NOW_MS, &h), &c, NOW_MS, &h);
        let a_bc = merge_states(&a, &merge_states(&b, &c, NOW_MS, &h), NOW_MS, &h);
        assert_eq!(ab_c.records, a_bc.records);
    }

    // -------------------------------------------------------------------------
    // Law 3: Idempotence (raw older-build states and normalized merges)
    // -------------------------------------------------------------------------

    /// **Law 3a-i (Idempotence — `apply(apply(S, E), E) == apply(S, E)` on raw
    /// state with unstamped older-build fact and markerless delete):**
    #[kani::proof]
    #[kani::unwind(4)]
    fn law3a_idempotence_apply_raw_fact_and_markerless() {
        let h = KaniHasher::<3, 2>;
        let mut raw = CoreState::empty(true);

        let c1: u8 = kani::any();
        let val_e: u8 = kani::any();
        kani::assume(c1 < 3 && val_e < 3);

        // Unstamped older-build fact (no hlc, no ver) + markerless delete.
        let f_old =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(c1, 0, 0));
        raw.records.insert(f_old.id, f_old);
        raw.deleted.insert(make_id(0, 4));

        let mut peer = raw.clone();
        causal_edit_fact(&mut peer, make_id(0, 1), val_e, 3, &h);
        let env = export_envelope(&peer, &raw, &h);
        let id_f = make_id(0, 1);
        let id_t = h.older_delete_id(make_id(0, 4));
        let mut expected_tomb =
            CoreRecord::minimal(id_t, CoreKind::Tombstone, 0, KaniPayload::default());
        expected_tomb.tombstone_of = Some(make_id(0, 4));
        // Sound check + flat envelope witness (`assert_eq!` proves env == env_cut).
        assert_eq!(env.records.len(), 2);
        assert!(env.deleted.is_empty());
        assert_eq!(env.records.at(0).0, id_f);
        assert_eq!(env.records.at(1).0, id_t);
        assert_eq!(env.records.at(0).1, peer.records[&id_f]);
        assert_eq!(env.records.at(1).1, expected_tomb);
        let mut env_cut = Envelope::empty();
        env_cut
            .records
            .push_sorted(id_f, peer.records[&id_f].clone());
        env_cut.records.push_sorted(id_t, expected_tomb.clone());

        let once = apply_envelope(&raw, &env_cut, NOW_MS, &h);
        assert_eq!(once.records.len(), 2);
        assert!(once.deleted.is_empty());
        assert_eq!(once.records.at(0).0, id_f);
        assert_eq!(once.records.at(1).0, id_t);
        assert_eq!(once.records.at(0).1, peer.records[&id_f]);
        assert_eq!(once.records.at(1).1, expected_tomb);
        let mut once_cut = CoreState::empty(true);
        once_cut
            .records
            .push_sorted(id_f, peer.records[&id_f].clone());
        once_cut.records.push_sorted(id_t, expected_tomb);
        let twice = apply_envelope(&once_cut, &env_cut, NOW_MS, &h);
        assert_eq!(once_cut.records, twice.records);
    }

    /// **Law 3a-ii-a (Idempotence — older-build in-place superseded keyed mark,
    /// export + first apply):** proves `export_envelope(peer, raw) == env_cut`
    /// and `apply_envelope(raw, env_cut) == expected_once` (zero assumptions).
    #[kani::proof]
    #[kani::unwind(4)]
    fn law3a_idempotence_apply_raw_older_keyed_first() {
        let h = KaniHasher::<3, 2>;
        let mut raw = CoreState::empty(true);

        let val_e: u8 = kani::any();
        kani::assume(val_e < 3);

        let mut k1 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        k1.slot = Some(0);
        stamp_new(&mut k1, 1, &h);
        let k2_id = make_id(2, 2);
        let mut k2 = CoreRecord::minimal(k2_id, CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        k2.slot = Some(0);
        k2.supersedes = Some(k1.id);
        stamp_new(&mut k2, 2, &h);
        k1.superseded_by = Some(k2_id);
        k1.invalid_at = Some(0);
        raw.records.insert(k1.id, k1);
        raw.records.insert(k2.id, k2);

        let mut peer = raw.clone();
        causal_write_keyed(&mut peer, 0, make_id(3, 3), val_e, 3, false, &h);
        let env = export_envelope(&peer, &raw, &h);
        assert!(env.deleted.is_empty());
        assert_eq!(env.records, peer.records);
        let env_cut = Envelope {
            records: peer.records.clone(),
            deleted: crate::core::OrdSet::new(),
        };

        let once = apply_envelope(&raw, &env_cut, NOW_MS, &h);
        let mut expected_once = peer;
        {
            let k1_m = expected_once.records.get_mut(&make_id(0, 1)).unwrap();
            let old_ver = k1_m.ver.unwrap();
            k1_m.hlc_prev.insert((1, old_ver));
            k1_m.ver = Some(h.ver_mark_merged(h.version_hash(k1_m)));
        }
        assert_eq!(once, expected_once);
    }

    /// **Law 3a-ii-b (Idempotence — older-build in-place superseded keyed mark,
    /// second apply):** combined with `law3a_idempotence_apply_raw_older_keyed_first`
    /// by transitivity of `==`, proves `apply(apply(raw, env), env) == apply(raw, env)`
    /// for all `val_e ∈ 0..3`.
    #[kani::proof]
    #[kani::unwind(4)]
    fn law3a_idempotence_apply_raw_older_keyed_second() {
        let h = KaniHasher::<3, 2>;
        for val_e in 0..3u8 {
            let mut raw = CoreState::empty(true);
            let mut k1 =
                CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
            k1.slot = Some(0);
            stamp_new(&mut k1, 1, &h);
            let k2_id = make_id(2, 2);
            let mut k2 = CoreRecord::minimal(k2_id, CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
            k2.slot = Some(0);
            k2.supersedes = Some(k1.id);
            stamp_new(&mut k2, 2, &h);
            k1.superseded_by = Some(k2_id);
            k1.invalid_at = Some(0);
            raw.records.insert(k1.id, k1);
            raw.records.insert(k2.id, k2);

            let mut peer = raw;
            causal_write_keyed(&mut peer, 0, make_id(3, 3), val_e, 3, false, &h);
            let env_cut = Envelope {
                records: peer.records.clone(),
                deleted: crate::core::OrdSet::new(),
            };
            let mut expected_once = peer;
            {
                let k1_m = expected_once.records.get_mut(&make_id(0, 1)).unwrap();
                let old_ver = k1_m.ver.unwrap();
                k1_m.hlc_prev.insert((1, old_ver));
                k1_m.ver = Some(h.ver_mark_merged(h.version_hash(k1_m)));
            }
            let twice = apply_envelope(&expected_once, &env_cut, NOW_MS, &h);
            assert_eq!(expected_once.records, twice.records);
        }
    }

    /// **Law 3b-i (Idempotence — `merge(norm(X), norm(X)) == norm(X)` on raw
    /// state with unstamped older-build fact and markerless delete):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law3b_idempotence_normalize_fact_and_markerless() {
        let h = KaniHasher::<3, 3>;
        let mut raw = CoreState::empty(true);

        let c1: u8 = kani::any();
        kani::assume(c1 < 3);

        let f_old =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(c1, 0, 0));
        raw.records.insert(f_old.id, f_old);
        raw.deleted.insert(make_id(0, 4));

        let n = normalize(&raw, NOW_MS, &h);
        let nn = merge_states(&n, &n, NOW_MS, &h);
        assert_eq!(n.records, nn.records);
    }

    /// **Law 3b-ii (Idempotence — `merge(norm(X), norm(X)) == norm(X)` on raw
    /// state with older-build in-place superseded keyed mark):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law3b_idempotence_normalize_older_keyed_mark() {
        let h = KaniHasher::<3, 3>;
        let mut raw = CoreState::empty(true);

        let c1: u8 = kani::any();
        kani::assume(c1 < 3);

        let mut k1 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(c1, 0, 0));
        k1.slot = Some(0);
        stamp_new(&mut k1, 1, &h);
        let k2_id = make_id(2, 2);
        let mut k2 = CoreRecord::minimal(k2_id, CoreKind::Fact, 0, KaniPayload::new(2, 0, 0));
        k2.slot = Some(0);
        k2.supersedes = Some(k1.id);
        stamp_new(&mut k2, 2, &h);
        k1.superseded_by = Some(k2_id);
        k1.invalid_at = Some(0);
        raw.records.insert(k1.id, k1);
        raw.records.insert(k2.id, k2);

        let n = normalize(&raw, NOW_MS, &h);
        let nn = merge_states(&n, &n, NOW_MS, &h);
        assert_eq!(n.records, nn.records);
    }

    // -------------------------------------------------------------------------
    // Law 4: Delete permanence (tombstone, markerless, `saved_again`, `kept_copies`)
    // -------------------------------------------------------------------------

    /// **Law 4a-i (Delete permanence — tombstone delete):**
    #[kani::proof]
    #[kani::unwind(4)]
    fn law4a_delete_permanence_tombstone() {
        let h = KaniHasher::<3, 2>;
        let mut s0 = CoreState::empty(true);
        let target = make_id(0, 1);
        let mut f0 = CoreRecord::minimal(target, CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f0, 0, &h);
        s0.records.insert(f0.id, f0);

        let val_b: u8 = kani::any();
        let st_b: u8 = kani::any();
        kani::assume(val_b < 3 && st_b >= 1 && st_b <= 3);

        let mut a = s0.clone();
        let mut b = s0;
        causal_delete(&mut a, target, make_id(1, 10), 1, &h);
        causal_edit_fact(&mut b, target, val_b, st_b, &h);

        let ab = merge_states(&a, &b, NOW_MS, &h);
        let ba = merge_states(&b, &a, NOW_MS, &h);
        assert!(!ab.records.contains_key(&target));
        assert!(!ba.records.contains_key(&target));
        let ab_b = merge_states(&ab, &b, NOW_MS, &h);
        assert!(!ab_b.records.contains_key(&target));
        assert_eq!(ab.records, ba.records);
    }

    /// **Law 4a-ii (Delete permanence — older-build markerless delete):**
    #[kani::proof]
    #[kani::unwind(4)]
    fn law4a_delete_permanence_markerless() {
        let h = KaniHasher::<3, 2>;
        let mut s0 = CoreState::empty(true);
        let target = make_id(0, 1);
        let mut f0 = CoreRecord::minimal(target, CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f0, 0, &h);
        s0.records.insert(f0.id, f0);

        let val_b: u8 = kani::any();
        let st_b: u8 = kani::any();
        kani::assume(val_b < 3 && st_b >= 1 && st_b <= 3);

        let mut a = s0.clone();
        let mut b = s0;
        older_delete(&mut a, target);
        causal_edit_fact(&mut b, target, val_b, st_b, &h);

        let ab = merge_states(&a, &b, NOW_MS, &h);
        let ba = merge_states(&b, &a, NOW_MS, &h);
        assert!(!ab.records.contains_key(&target));
        assert!(!ba.records.contains_key(&target));
        let ab_b = merge_states(&ab, &b, NOW_MS, &h);
        assert!(!ab_b.records.contains_key(&target));
        assert_eq!(ab.records, ba.records);
    }

    /// **Law 4b (Delete permanence — `saved_again` predicate, `merge.rs:936-995`):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law4b_delete_permanence_saved_again() {
        let h = KaniHasher::<4, 2>;
        let val_a: u8 = kani::any();
        let val_b: u8 = kani::any();
        let st_b: u8 = kani::any();
        kani::assume(val_a < 3 && val_b < 3 && st_b >= 1 && st_b <= 3);

        let mut a = CoreState::empty(true);
        let t_orig = make_id(0, 1);
        write_turn_part(&mut a, t_orig, 0, 0, 0, Some(0), &h);
        causal_delete(&mut a, t_orig, make_id(1, 2), 1, &h);
        let t_resaved = make_id(2, 3);
        write_turn_part(&mut a, t_resaved, 0, 0, val_a, Some(2), &h);

        let mut b = CoreState::empty(true);
        let t_peer = make_id(0, 4); // earlier timestamp than t_resaved!
        write_turn_part(&mut b, t_peer, 0, 0, val_b, Some(st_b), &h);

        let ab = merge_states(&a, &b, NOW_MS, &h);
        let ba = merge_states(&b, &a, NOW_MS, &h);
        assert!(ab.records.contains_key(&t_resaved));
        assert!(!ab.records.contains_key(&t_peer));
        assert!(!ab.records.contains_key(&t_orig));
        assert_eq!(ab.records, ba.records);
    }

    /// **Lemma (Fact conflict merge):** proves `merge_states(a, b)` equals
    /// [`expected_fact_conflict_merge`] for all `val_a != val_b ∈ 0..3`, used
    /// by Laws 4c and 5a for compositional single-merge verification.
    #[kani::proof]
    #[kani::unwind(5)]
    fn lemma_fact_conflict_merge() {
        let h = KaniHasher::<3, 3>;
        let val_a: u8 = kani::any();
        let val_b: u8 = kani::any();
        kani::assume(val_a < 3 && val_b < 3 && val_a != val_b);

        let mut s0 = CoreState::empty(true);
        let src = make_id(0, 1);
        let mut f0 = CoreRecord::minimal(src, CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f0, 0, &h);
        s0.records.insert(f0.id, f0.clone());

        let mut a = s0.clone();
        let mut b = s0;
        causal_edit_fact(&mut a, src, val_a, 1, &h);
        causal_edit_fact(&mut b, src, val_b, 2, &h);

        let m = merge_states(&a, &b, NOW_MS, &h);
        let (expected_m, cp_id) =
            expected_fact_conflict_merge(&f0, &a.records[&src], &b.records[&src], &h);
        assert_eq!(m, expected_m);
        assert!(
            pristine_copy(&expected_m.records[&cp_id], &h)
                && expected_m.records[&cp_id].merge_source == Some(src)
        );
    }

    /// **Law 4c-i (Delete permanence — `RB-020.3` `kept_copies` vs merged state):**
    /// Uses `lemma_fact_conflict_merge` (`m == merge(a, b)`). Concrete `val_a`
    /// loop keeps `cp_id` concrete in `OrdMap` while `val_b` stays symbolic.
    #[kani::proof]
    #[kani::unwind(5)]
    fn law4c_delete_permanence_kept_copies_vs_merged() {
        let h = KaniHasher::<3, 3>;
        for val_a in 0..3u8 {
            let val_b: u8 = kani::any();
            kani::assume(val_b < 3 && val_a != val_b);

            let mut s0 = CoreState::empty(true);
            let src = make_id(0, 1);
            let mut f0 = CoreRecord::minimal(src, CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
            stamp_new(&mut f0, 0, &h);
            s0.records.insert(f0.id, f0.clone());

            let mut a = s0.clone();
            let mut b = s0;
            causal_edit_fact(&mut a, src, val_a, 1, &h);
            causal_edit_fact(&mut b, src, val_b, 2, &h);

            let (m, cp_id) =
                expected_fact_conflict_merge(&f0, &a.records[&src], &b.records[&src], &h);
            let mut x = m.clone();
            causal_delete(&mut x, src, make_id(3, 15), 3, &h);

            let xm = merge_states(&x, &m, NOW_MS, &h);
            assert!(!xm.records.contains_key(&src));
            assert!(xm.records.contains_key(&cp_id));
        }
    }

    /// **Law 4c-ii (Delete permanence — `RB-020.3` `kept_copies` vs pre-delete replicas):**
    /// Uses `lemma_fact_conflict_merge` (`m == merge(a, b)`).
    #[kani::proof]
    #[kani::unwind(5)]
    fn law4c_delete_permanence_kept_copies_vs_replicas() {
        let h = KaniHasher::<3, 3>;
        for val_a in 0..3u8 {
            let val_b: u8 = kani::any();
            kani::assume(val_b < 3 && val_a != val_b);

            let mut s0 = CoreState::empty(true);
            let src = make_id(0, 1);
            let mut f0 = CoreRecord::minimal(src, CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
            stamp_new(&mut f0, 0, &h);
            s0.records.insert(f0.id, f0.clone());

            let mut a = s0.clone();
            let mut b = s0;
            causal_edit_fact(&mut a, src, val_a, 1, &h);
            causal_edit_fact(&mut b, src, val_b, 2, &h);

            let (m, cp_id) =
                expected_fact_conflict_merge(&f0, &a.records[&src], &b.records[&src], &h);
            let mut x = m;
            causal_delete(&mut x, src, make_id(3, 15), 3, &h);

            let xa = merge_states(&x, &a, NOW_MS, &h);
            assert!(!xa.records.contains_key(&src));
            assert!(xa.records.contains_key(&cp_id));

            let bx = merge_states(&b, &x, NOW_MS, &h);
            assert!(!bx.records.contains_key(&src));
            assert!(bx.records.contains_key(&cp_id));
        }
    }

    // -------------------------------------------------------------------------
    // Law 5: Settled-conflict permanence
    // -------------------------------------------------------------------------

    /// Construct the exact expected keyed-slot conflict merge `merge(a, b)` for
    /// two concurrent writes `k_a` (id `(1,2)`, stamp 1) and `k_b` (id `(2,3)`,
    /// stamp 2, `val_a != val_b`) over `k0` (id `(0,1)`, stamp 0).
    fn expected_keyed_conflict_merge<const BIG: usize, const SMALL: usize>(
        k0: &CoreRecord<KaniHasher<BIG, SMALL>>,
        a_k0: &CoreRecord<KaniHasher<BIG, SMALL>>,
        b_k0: &CoreRecord<KaniHasher<BIG, SMALL>>,
        k_a: &CoreRecord<KaniHasher<BIG, SMALL>>,
        k_b: &CoreRecord<KaniHasher<BIG, SMALL>>,
        h: &KaniHasher<BIG, SMALL>,
    ) -> CoreState<KaniHasher<BIG, SMALL>> {
        let mut m_k0 = b_k0.clone();
        m_k0.superseded_by = Some(k_a.id);
        m_k0.invalid_at = Some(0);
        m_k0.merge_heads
            .push_sorted((1, a_k0.ver.unwrap(), h.group_hash(a_k0)));
        m_k0.merge_heads
            .push_sorted((2, b_k0.ver.unwrap(), h.group_hash(b_k0)));
        m_k0.ver = Some(h.ver_mark_merged(h.version_hash(&m_k0)));
        m_k0.hlc_prev.clear();
        m_k0.hlc_prev.push_sorted((0, k0.ver.unwrap()));
        m_k0.hlc_prev.push_sorted((1, a_k0.ver.unwrap()));
        m_k0.hlc_prev.push_sorted((2, b_k0.ver.unwrap()));

        let mut m_ka = k_a.clone();
        m_ka.superseded_by = Some(k_b.id);
        m_ka.invalid_at = Some(0);
        m_ka.merge_conflict = true;
        let ka_old = m_ka.ver.unwrap();
        m_ka.ver = Some(h.ver_mark_merged(h.version_hash(&m_ka)));
        m_ka.hlc_prev.insert((1, ka_old));

        let mut m_kb = k_b.clone();
        m_kb.supersedes = Some(k_a.id);
        m_kb.merge_linked = MergeLinked::LinkedTo(k0.id);
        let kb_old = m_kb.ver.unwrap();
        m_kb.ver = Some(h.ver_mark_merged(h.version_hash(&m_kb)));
        m_kb.hlc_prev.insert((2, kb_old));

        let mut st = CoreState::empty(true);
        st.records.push_sorted(m_k0.id, m_k0);
        st.records.push_sorted(m_ka.id, m_ka);
        st.records.push_sorted(m_kb.id, m_kb);
        st
    }

    fn check_law5a_vs_merged(val_a: u8) {
        let h = KaniHasher::<3, 3>;
        let val_b: u8 = kani::any();
        let val_settle: u8 = kani::any();
        kani::assume(val_b < 3 && val_settle < 3 && val_a != val_b);

        let mut s0 = CoreState::empty(true);
        let src = make_id(0, 1);
        let mut f0 = CoreRecord::minimal(src, CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f0, 0, &h);
        s0.records.insert(f0.id, f0.clone());

        let mut a = s0.clone();
        let mut b = s0;
        causal_edit_fact(&mut a, src, val_a, 1, &h);
        causal_edit_fact(&mut b, src, val_b, 2, &h);
        let (m, cp_id) = expected_fact_conflict_merge(&f0, &a.records[&src], &b.records[&src], &h);

        let mut c = m.clone();
        causal_edit_fact(&mut c, src, val_settle, 3, &h);

        let out = merge_states(&c, &m, NOW_MS, &h);
        assert!(!out.records.contains_key(&cp_id));
        assert!(!out.records[&src].merge_conflict);
    }

    fn check_law5a_vs_replicas(val_a: u8) {
        let h = KaniHasher::<3, 3>;
        let val_b: u8 = kani::any();
        let val_settle: u8 = kani::any();
        kani::assume(val_b < 3 && val_settle < 3 && val_a != val_b);

        let mut s0 = CoreState::empty(true);
        let src = make_id(0, 1);
        let mut f0 = CoreRecord::minimal(src, CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f0, 0, &h);
        s0.records.insert(f0.id, f0.clone());

        let mut a = s0.clone();
        let mut b = s0;
        causal_edit_fact(&mut a, src, val_a, 1, &h);
        causal_edit_fact(&mut b, src, val_b, 2, &h);
        let (m, cp_id) = expected_fact_conflict_merge(&f0, &a.records[&src], &b.records[&src], &h);

        let mut c = m;
        causal_edit_fact(&mut c, src, val_settle, 3, &h);

        let ca = merge_states(&c, &a, NOW_MS, &h);
        assert!(!ca.records.contains_key(&cp_id));
        assert!(!ca.records[&src].merge_conflict);

        let cb = merge_states(&c, &b, NOW_MS, &h);
        assert!(!cb.records.contains_key(&cp_id));
        assert!(!cb.records[&src].merge_conflict);
    }

    /// **Law 5a-i (`val_a = 0`, symbolic `val_b, val_settle ∈ 0..3`):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law5a_settled_conflict_fact_vs_merged_a0() {
        check_law5a_vs_merged(0);
    }

    /// **Law 5a-ii (`val_a = 1`, symbolic `val_b, val_settle ∈ 0..3`):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law5a_settled_conflict_fact_vs_merged_a1() {
        check_law5a_vs_merged(1);
    }

    /// **Law 5a-iii (`val_a = 2`, symbolic `val_b, val_settle ∈ 0..3`):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law5a_settled_conflict_fact_vs_merged_a2() {
        check_law5a_vs_merged(2);
    }

    /// **Law 5a-iv (vs pre-conflict replicas, `val_a = 0`):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law5a_settled_conflict_fact_vs_replicas_a0() {
        check_law5a_vs_replicas(0);
    }

    /// **Law 5a-v (vs pre-conflict replicas, `val_a = 1`):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law5a_settled_conflict_fact_vs_replicas_a1() {
        check_law5a_vs_replicas(1);
    }

    /// **Law 5a-vi (vs pre-conflict replicas, `val_a = 2`):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law5a_settled_conflict_fact_vs_replicas_a2() {
        check_law5a_vs_replicas(2);
    }

    /// **Lemma (Keyed-slot conflict merge):** proves `merge_states(a, b)`
    /// equals [`expected_keyed_conflict_merge`] for all distinct
    /// `val_a, val_b ∈ 1..=3` (base `k0` has content `0`, so both concurrent
    /// writes differ from `k0` and from each other and flag `k_a`).
    #[kani::proof]
    #[kani::unwind(5)]
    fn lemma_keyed_conflict_merge() {
        let h = KaniHasher::<4, 3>;
        let val_a: u8 = kani::any();
        let val_b: u8 = kani::any();
        kani::assume(val_a >= 1 && val_a <= 3 && val_b >= 1 && val_b <= 3 && val_a != val_b);

        let mut s0 = CoreState::empty(true);
        let mut k0 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        k0.slot = Some(0);
        stamp_new(&mut k0, 0, &h);
        s0.records.insert(k0.id, k0.clone());

        let mut a = s0.clone();
        let mut b = s0;
        causal_write_keyed(&mut a, 0, make_id(1, 2), val_a, 1, false, &h);
        causal_write_keyed(&mut b, 0, make_id(2, 3), val_b, 2, false, &h);
        let m = merge_states(&a, &b, NOW_MS, &h);
        let expected_m = expected_keyed_conflict_merge(
            &k0,
            &a.records[&k0.id],
            &b.records[&k0.id],
            &a.records[&make_id(1, 2)],
            &b.records[&make_id(2, 3)],
            &h,
        );
        assert_eq!(m, expected_m);
        assert!(expected_m.records[&make_id(1, 2)].merge_conflict);
    }

    /// **Law 5b-i (Settled-conflict permanence — keyed-slot vs conflict merge):**
    /// Uses `lemma_keyed_conflict_merge` (`m == merge(a, b)`). Concrete
    /// `(val_a, val_b)` keeps shared-id payloads concrete (`same_visible` folds)
    /// while `val_settle ∈ 0..4` stays fully symbolic (covers base `0`, `val_a`,
    /// `val_b`, and fresh `3`).
    #[kani::proof]
    #[kani::unwind(5)]
    fn law5b_settled_conflict_keyed_slot_vs_merged() {
        let h = KaniHasher::<4, 3>;
        let val_settle: u8 = kani::any();
        kani::assume(val_settle < 4);

        let mut s0 = CoreState::empty(true);
        let mut k0 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        k0.slot = Some(0);
        stamp_new(&mut k0, 0, &h);
        s0.records.insert(k0.id, k0.clone());

        let mut a = s0.clone();
        let mut b = s0;
        causal_write_keyed(&mut a, 0, make_id(1, 2), 1, 1, false, &h);
        causal_write_keyed(&mut b, 0, make_id(2, 3), 2, 2, false, &h);
        let m = expected_keyed_conflict_merge(
            &k0,
            &a.records[&k0.id],
            &b.records[&k0.id],
            &a.records[&make_id(1, 2)],
            &b.records[&make_id(2, 3)],
            &h,
        );

        let mut c = m.clone();
        causal_write_keyed(&mut c, 0, make_id(3, 4), val_settle, 3, true, &h);

        let out = merge_states(&c, &m, NOW_MS, &h);
        assert!(!out
            .records
            .values()
            .any(|r| r.slot == Some(0) && r.merge_conflict));
    }

    /// **Law 5b-ii (Settled-conflict permanence — keyed-slot vs pre-conflict replicas):**
    /// Uses `lemma_keyed_conflict_merge` (`m == merge(a, b)`).
    #[kani::proof]
    #[kani::unwind(5)]
    fn law5b_settled_conflict_keyed_slot_vs_replicas() {
        let h = KaniHasher::<4, 3>;
        let val_settle: u8 = kani::any();
        kani::assume(val_settle < 4);

        let mut s0 = CoreState::empty(true);
        let mut k0 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        k0.slot = Some(0);
        stamp_new(&mut k0, 0, &h);
        s0.records.insert(k0.id, k0.clone());

        let mut a = s0.clone();
        let mut b = s0;
        causal_write_keyed(&mut a, 0, make_id(1, 2), 1, 1, false, &h);
        causal_write_keyed(&mut b, 0, make_id(2, 3), 2, 2, false, &h);
        let m = expected_keyed_conflict_merge(
            &k0,
            &a.records[&k0.id],
            &b.records[&k0.id],
            &a.records[&make_id(1, 2)],
            &b.records[&make_id(2, 3)],
            &h,
        );

        let mut c = m;
        causal_write_keyed(&mut c, 0, make_id(3, 4), val_settle, 3, true, &h);

        let ca = merge_states(&c, &a, NOW_MS, &h);
        assert!(!ca
            .records
            .values()
            .any(|r| r.slot == Some(0) && r.merge_conflict));

        let cb = merge_states(&c, &b, NOW_MS, &h);
        assert!(!cb
            .records
            .values()
            .any(|r| r.slot == Some(0) && r.merge_conflict));
    }

    /// **Law 5c (Settled-conflict permanence — essence conflict):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law5c_settled_conflict_essence() {
        let h = KaniHasherHist::<3, 3>;
        let val_a: u8 = kani::any();
        let val_b: u8 = kani::any();
        let val_settle: u8 = kani::any();
        kani::assume(val_a < 3 && val_b < 3 && val_settle < 3 && val_a != val_b);

        let mut s0 = CoreState::empty(true);
        let eid = make_id(0, 1);
        let mut e0 = CoreRecord::minimal(eid, CoreKind::Essence, 0, KaniPayload::new(0, 0, 0));
        e0.status = Some(CoreStatus::Other(0));
        stamp_new(&mut e0, 0, &h);
        s0.records.insert(e0.id, e0);

        let mut a = s0.clone();
        let mut b = s0;
        causal_edit_essence(&mut a, eid, Some(val_a), false, 1, &h);
        causal_edit_essence(&mut b, eid, Some(val_b), false, 2, &h);
        let m = merge_states(&a, &b, NOW_MS, &h);
        assert!(m.records[&eid].merge_conflict);

        let mut c = m.clone();
        causal_edit_essence(&mut c, eid, Some(val_settle), false, 3, &h);

        for pre in [&a, &b, &m] {
            let out = merge_states(&c, pre, NOW_MS, &h);
            assert!(!out.records[&eid].merge_conflict);
        }
    }

    // -------------------------------------------------------------------------
    // Law 6: Oracle equivalence against `merge_core` on BOTH single-envelope
    //        AND 2-envelope split exports (including disjoint turn parts)
    // -------------------------------------------------------------------------

    /// **Law 6a-i-a (Oracle equivalence — single-envelope + split verification
    /// on independent edited facts):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law6a_oracle_fact_edits_single() {
        let h = KaniHasher::<4, 3>;
        let mut s0 = CoreState::empty(true);

        let id1 = make_id(0, 1);
        let id2 = make_id(0, 2);
        let mut f1 = CoreRecord::minimal(id1, CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1);

        let mut f2 = CoreRecord::minimal(id2, CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        stamp_new(&mut f2, 0, &h);
        s0.records.insert(f2.id, f2);

        let val_a: u8 = kani::any();
        let val_b1: u8 = kani::any();
        let val_b2: u8 = kani::any();
        kani::assume(val_a < 3 && val_b1 < 3 && val_b2 < 3);

        let mut a = s0.clone();
        causal_edit_fact(&mut a, id1, val_a, 1, &h);

        let mut b = s0.clone();
        causal_edit_fact(&mut b, id1, val_b1, 2, &h);
        causal_edit_fact(&mut b, id2, val_b2, 3, &h);

        let env = export_envelope(&b, &s0, &h);
        assert!(env.deleted.is_empty());
        assert_eq!(env.records, b.records);
        let (e1, e2) = split_envelopes(&env, |rec| rec.id != id1);
        assert_eq!(e1.records.len(), 1);
        assert_eq!(e1.records[&id1], b.records[&id1]);
        assert_eq!(e2.records.len(), 1);
        assert_eq!(e2.records[&id2], b.records[&id2]);

        let env_c = Envelope {
            records: b.records.clone(),
            deleted: crate::core::OrdSet::new(),
        };
        let oracle = merge_states(&a, &b, NOW_MS, &h);
        let single = apply_envelope(&a, &env_c, NOW_MS, &h);
        assert_eq!(single.records, oracle.records);
    }

    /// **Law 6a-i-b (Oracle equivalence — 2-envelope split in BOTH orders on
    /// independent edited facts):** uses `lemma_fact_conflict_merge` (`a + e1`)
    /// and proves `apply(apply(a, e1), e2) == apply(apply(a, e2), e1) == merge(a, b)`.
    #[kani::proof]
    #[kani::unwind(5)]
    fn law6a_oracle_fact_edits_split() {
        let h = KaniHasher::<4, 3>;
        let val_a: u8 = 1;
        let val_b1: u8 = kani::any();
        let val_b2: u8 = kani::any();
        kani::assume(val_b1 < 3 && val_b2 < 3 && val_a != val_b1);

        let mut s0 = CoreState::empty(true);
        let id1 = make_id(0, 1);
        let id2 = make_id(0, 2);
        let mut f1 = CoreRecord::minimal(id1, CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1.clone());

        let mut f2 = CoreRecord::minimal(id2, CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        stamp_new(&mut f2, 0, &h);
        s0.records.insert(f2.id, f2.clone());

        let mut a = s0.clone();
        causal_edit_fact(&mut a, id1, val_a, 1, &h);

        let mut b = s0;
        causal_edit_fact(&mut b, id1, val_b1, 2, &h);
        causal_edit_fact(&mut b, id2, val_b2, 3, &h);

        let mut e1 = Envelope::empty();
        e1.records.push_sorted(id1, b.records[&id1].clone());
        let mut e2 = Envelope::empty();
        e2.records.push_sorted(id2, b.records[&id2].clone());

        // Step a + e2 == [a.f1, b.f2]
        let mut a_e2_expected = CoreState::empty(true);
        a_e2_expected
            .records
            .push_sorted(id1, a.records[&id1].clone());
        a_e2_expected
            .records
            .push_sorted(id2, b.records[&id2].clone());
        assert_eq!(
            apply_envelope(&a, &e2, NOW_MS, &h).records,
            a_e2_expected.records
        );

        // Step a + e1 == [m_f1, f2, cp] (proven by lemma_fact_conflict_merge)
        let (m_f1, cp_id) =
            expected_fact_conflict_merge(&f1, &a.records[&id1], &b.records[&id1], &h);
        let mut a_e1_expected = CoreState::empty(true);
        a_e1_expected
            .records
            .push_sorted(id1, m_f1.records[&id1].clone());
        a_e1_expected.records.push_sorted(id2, f2);
        a_e1_expected
            .records
            .push_sorted(cp_id, m_f1.records[&cp_id].clone());

        let oracle = merge_states(&a, &b, NOW_MS, &h);
        let s_12 = apply_envelope(&a_e1_expected, &e2, NOW_MS, &h);
        let s_21 = apply_envelope(&a_e2_expected, &e1, NOW_MS, &h);
        assert_eq!(s_12.records, oracle.records);
        assert_eq!(s_21.records, oracle.records);
    }

    /// **Law 6a-ii-a (Oracle equivalence — single-envelope + split verification
    /// with tombstone delete):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law6a_oracle_tombstone_single() {
        let h = KaniHasher::<4, 3>;
        let mut s0 = CoreState::empty(true);

        let id1 = make_id(0, 1);
        let id2 = make_id(0, 2);
        let mut f1 = CoreRecord::minimal(id1, CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1);

        let mut f2 = CoreRecord::minimal(id2, CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        stamp_new(&mut f2, 0, &h);
        s0.records.insert(f2.id, f2);

        let val_a: u8 = kani::any();
        let val_b1: u8 = kani::any();
        kani::assume(val_a < 3 && val_b1 < 3);

        let mut a = s0.clone();
        causal_edit_fact(&mut a, id1, val_a, 1, &h);

        let mut b = s0.clone();
        causal_edit_fact(&mut b, id1, val_b1, 2, &h);
        causal_delete(&mut b, id2, make_id(3, 10), 3, &h);

        let env = export_envelope(&b, &s0, &h);
        assert!(env.deleted.is_empty());
        assert_eq!(env.records, b.records);
        let (e1, e2) = split_envelopes(&env, |rec| rec.id != id1);
        assert_eq!(e1.records.len(), 1);
        assert_eq!(e1.records[&id1], b.records[&id1]);
        assert_eq!(e2.records.len(), 1);
        assert_eq!(e2.records[&make_id(3, 10)], b.records[&make_id(3, 10)]);

        let env_c = Envelope {
            records: b.records.clone(),
            deleted: crate::core::OrdSet::new(),
        };
        let oracle = merge_states(&a, &b, NOW_MS, &h);
        let single = apply_envelope(&a, &env_c, NOW_MS, &h);
        assert_eq!(single.records, oracle.records);
    }

    /// **Law 6a-ii-b (Oracle equivalence — 2-envelope split in BOTH orders with
    /// tombstone delete):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law6a_oracle_tombstone_split() {
        let h = KaniHasher::<4, 3>;
        let val_a: u8 = 1;
        let val_b1: u8 = kani::any();
        kani::assume(val_b1 < 3 && val_a != val_b1);

        let mut s0 = CoreState::empty(true);
        let id1 = make_id(0, 1);
        let id2 = make_id(0, 2);
        let tomb_id = make_id(3, 10);
        let mut f1 = CoreRecord::minimal(id1, CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1.clone());

        let mut f2 = CoreRecord::minimal(id2, CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        stamp_new(&mut f2, 0, &h);
        s0.records.insert(f2.id, f2.clone());

        let mut a = s0.clone();
        causal_edit_fact(&mut a, id1, val_a, 1, &h);

        let mut b = s0;
        causal_edit_fact(&mut b, id1, val_b1, 2, &h);
        causal_delete(&mut b, id2, tomb_id, 3, &h);

        let mut e1 = Envelope::empty();
        e1.records.push_sorted(id1, b.records[&id1].clone());
        let mut e2 = Envelope::empty();
        e2.records.push_sorted(tomb_id, b.records[&tomb_id].clone());

        let mut a_e2_expected = CoreState::empty(true);
        a_e2_expected
            .records
            .push_sorted(id1, a.records[&id1].clone());
        a_e2_expected
            .records
            .push_sorted(tomb_id, b.records[&tomb_id].clone());
        assert_eq!(
            apply_envelope(&a, &e2, NOW_MS, &h).records,
            a_e2_expected.records
        );

        let (m_f1, cp_id) =
            expected_fact_conflict_merge(&f1, &a.records[&id1], &b.records[&id1], &h);
        let mut a_e1_expected = CoreState::empty(true);
        a_e1_expected
            .records
            .push_sorted(id1, m_f1.records[&id1].clone());
        a_e1_expected.records.push_sorted(id2, f2);
        a_e1_expected
            .records
            .push_sorted(cp_id, m_f1.records[&cp_id].clone());

        let oracle = merge_states(&a, &b, NOW_MS, &h);
        let s_12 = apply_envelope(&a_e1_expected, &e2, NOW_MS, &h);
        let s_21 = apply_envelope(&a_e2_expected, &e1, NOW_MS, &h);
        assert_eq!(s_12.records, oracle.records);
        assert_eq!(s_21.records, oracle.records);
    }

    /// **Law 6a-iii-a (Oracle equivalence — single-envelope + split verification
    /// with markerless older delete):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law6a_oracle_markerless_single() {
        let h = KaniHasher::<4, 3>;
        let mut s0 = CoreState::empty(true);

        let id1 = make_id(0, 1);
        let id2 = make_id(0, 2);
        let tomb_id = h.older_delete_id(id2);
        let mut f1 = CoreRecord::minimal(id1, CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1);

        let mut f2 = CoreRecord::minimal(id2, CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        stamp_new(&mut f2, 0, &h);
        s0.records.insert(f2.id, f2);

        let val_a: u8 = kani::any();
        let val_b1: u8 = kani::any();
        kani::assume(val_a < 3 && val_b1 < 3);

        let mut a = s0.clone();
        causal_edit_fact(&mut a, id1, val_a, 1, &h);

        let mut b = s0.clone();
        causal_edit_fact(&mut b, id1, val_b1, 2, &h);
        older_delete(&mut b, id2);

        let mut tomb = CoreRecord::minimal(tomb_id, CoreKind::Tombstone, 0, KaniPayload::default());
        tomb.tombstone_of = Some(id2);

        let env = export_envelope(&b, &s0, &h);
        assert!(env.deleted.is_empty());
        assert_eq!(env.records.len(), 2);
        assert_eq!(env.records[&id1], b.records[&id1]);
        assert_eq!(env.records[&tomb_id], tomb);
        let (e1, e2) = split_envelopes(&env, |rec| rec.id != id1);
        assert_eq!(e1.records.len(), 1);
        assert_eq!(e1.records[&id1], b.records[&id1]);
        assert_eq!(e2.records.len(), 1);
        assert_eq!(e2.records[&tomb_id], tomb);

        let mut env_c = Envelope::empty();
        env_c.records.push_sorted(id1, b.records[&id1].clone());
        env_c.records.push_sorted(tomb_id, tomb);
        let oracle = merge_states(&a, &b, NOW_MS, &h);
        let single = apply_envelope(&a, &env_c, NOW_MS, &h);
        assert_eq!(single.records, oracle.records);
    }

    /// **Law 6a-iii-b (Oracle equivalence — 2-envelope split in BOTH orders with
    /// markerless older delete):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law6a_oracle_markerless_split() {
        let h = KaniHasher::<4, 3>;
        let val_a: u8 = 1;
        let val_b1: u8 = kani::any();
        kani::assume(val_b1 < 3 && val_a != val_b1);

        let mut s0 = CoreState::empty(true);
        let id1 = make_id(0, 1);
        let id2 = make_id(0, 2);
        let tomb_id = h.older_delete_id(id2);
        let mut f1 = CoreRecord::minimal(id1, CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        stamp_new(&mut f1, 0, &h);
        s0.records.insert(f1.id, f1.clone());

        let mut f2 = CoreRecord::minimal(id2, CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        stamp_new(&mut f2, 0, &h);
        s0.records.insert(f2.id, f2.clone());

        let mut a = s0.clone();
        causal_edit_fact(&mut a, id1, val_a, 1, &h);

        let mut b = s0;
        causal_edit_fact(&mut b, id1, val_b1, 2, &h);
        older_delete(&mut b, id2);

        let mut tomb = CoreRecord::minimal(tomb_id, CoreKind::Tombstone, 0, KaniPayload::default());
        tomb.tombstone_of = Some(id2);

        let mut e1 = Envelope::empty();
        e1.records.push_sorted(id1, b.records[&id1].clone());
        let mut e2 = Envelope::empty();
        e2.records.push_sorted(tomb_id, tomb.clone());

        let mut a_e2_expected = CoreState::empty(true);
        a_e2_expected
            .records
            .push_sorted(id1, a.records[&id1].clone());
        a_e2_expected.records.push_sorted(tomb_id, tomb);
        assert_eq!(
            apply_envelope(&a, &e2, NOW_MS, &h).records,
            a_e2_expected.records
        );

        let (m_f1, cp_id) =
            expected_fact_conflict_merge(&f1, &a.records[&id1], &b.records[&id1], &h);
        let mut a_e1_expected = CoreState::empty(true);
        a_e1_expected
            .records
            .push_sorted(id1, m_f1.records[&id1].clone());
        a_e1_expected.records.push_sorted(id2, f2);
        a_e1_expected
            .records
            .push_sorted(cp_id, m_f1.records[&cp_id].clone());

        let oracle = merge_states(&a, &b, NOW_MS, &h);
        let s_12 = apply_envelope(&a_e1_expected, &e2, NOW_MS, &h);
        let s_21 = apply_envelope(&a_e2_expected, &e1, NOW_MS, &h);
        assert_eq!(s_12.records, oracle.records);
        assert_eq!(s_21.records, oracle.records);
    }

    /// **Law 6b-i (Oracle equivalence — single-envelope + split verification on
    /// keyed slots + independent fact):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law6b_oracle_keyed_slots_single() {
        let h = KaniHasher::<4, 3>;
        let mut s0 = CoreState::empty(true);

        let mut k0 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        k0.slot = Some(0);
        stamp_new(&mut k0, 0, &h);
        s0.records.insert(k0.id, k0);

        let id_f = make_id(0, 2);
        let mut f0 = CoreRecord::minimal(id_f, CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        stamp_new(&mut f0, 0, &h);
        s0.records.insert(f0.id, f0);

        let val_a: u8 = kani::any();
        let val_b: u8 = kani::any();
        kani::assume(val_a < 3 && val_b < 3);

        let mut a = s0.clone();
        causal_write_keyed(&mut a, 0, make_id(1, 3), val_a, 1, false, &h);

        let mut b = s0.clone();
        causal_write_keyed(&mut b, 0, make_id(2, 4), val_b, 2, false, &h);
        causal_edit_fact(&mut b, id_f, 2, 3, &h);

        let env = export_envelope(&b, &s0, &h);
        assert!(env.deleted.is_empty());
        assert_eq!(env.records, b.records);
        let (e1, e2) = split_envelopes(&env, |rec| rec.slot != Some(0));
        assert_eq!(e1.records.len(), 2);
        assert_eq!(e1.records[&make_id(0, 1)], b.records[&make_id(0, 1)]);
        assert_eq!(e1.records[&make_id(2, 4)], b.records[&make_id(2, 4)]);
        assert_eq!(e2.records.len(), 1);
        assert_eq!(e2.records[&id_f], b.records[&id_f]);

        let env_c = Envelope {
            records: b.records.clone(),
            deleted: crate::core::OrdSet::new(),
        };
        let oracle = merge_states(&a, &b, NOW_MS, &h);
        let single = apply_envelope(&a, &env_c, NOW_MS, &h);
        assert_eq!(single.records, oracle.records);
    }

    /// **Law 6b-ii (Oracle equivalence — 2-envelope split in BOTH orders on
    /// keyed slots + independent fact):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law6b_oracle_keyed_slots_split() {
        let h = KaniHasher::<4, 3>;
        let val_f: u8 = kani::any();
        kani::assume(val_f < 3);

        let mut s0 = CoreState::empty(true);
        let mut k0 =
            CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
        k0.slot = Some(0);
        stamp_new(&mut k0, 0, &h);
        s0.records.insert(k0.id, k0.clone());

        let id_f = make_id(0, 2);
        let mut f0 = CoreRecord::minimal(id_f, CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
        stamp_new(&mut f0, 0, &h);
        s0.records.insert(f0.id, f0.clone());

        let mut a = s0.clone();
        causal_write_keyed(&mut a, 0, make_id(1, 2), 1, 1, false, &h);

        let mut b = s0;
        causal_write_keyed(&mut b, 0, make_id(2, 3), 2, 2, false, &h);
        causal_edit_fact(&mut b, id_f, val_f, 3, &h);

        let mut e1 = Envelope::empty();
        e1.records.push_sorted(k0.id, b.records[&k0.id].clone());
        e1.records
            .push_sorted(make_id(2, 3), b.records[&make_id(2, 3)].clone());
        let mut e2 = Envelope::empty();
        e2.records.push_sorted(id_f, b.records[&id_f].clone());

        let mut a_e2_expected = CoreState::empty(true);
        a_e2_expected
            .records
            .push_sorted(k0.id, a.records[&k0.id].clone());
        a_e2_expected
            .records
            .push_sorted(id_f, b.records[&id_f].clone());
        a_e2_expected
            .records
            .push_sorted(make_id(1, 2), a.records[&make_id(1, 2)].clone());
        assert_eq!(
            apply_envelope(&a, &e2, NOW_MS, &h).records,
            a_e2_expected.records
        );

        let m_slot = expected_keyed_conflict_merge(
            &k0,
            &a.records[&k0.id],
            &b.records[&k0.id],
            &a.records[&make_id(1, 2)],
            &b.records[&make_id(2, 3)],
            &h,
        );
        let mut a_e1_expected = CoreState::empty(true);
        a_e1_expected
            .records
            .push_sorted(k0.id, m_slot.records[&k0.id].clone());
        a_e1_expected.records.push_sorted(id_f, f0);
        a_e1_expected
            .records
            .push_sorted(make_id(1, 2), m_slot.records[&make_id(1, 2)].clone());
        a_e1_expected
            .records
            .push_sorted(make_id(2, 3), m_slot.records[&make_id(2, 3)].clone());

        let oracle = merge_states(&a, &b, NOW_MS, &h);
        let s_12 = apply_envelope(&a_e1_expected, &e2, NOW_MS, &h);
        let s_21 = apply_envelope(&a_e2_expected, &e1, NOW_MS, &h);
        assert_eq!(s_12.records, oracle.records);
        assert_eq!(s_21.records, oracle.records);
    }

    /// **Law 6c-i (Disjoint turn-part 2-envelope split — peer holds part 0,
    /// incoming split delivers competing part 0 (higher id) and disjoint part 1
    /// separately, `RB-021.4` item 4):**
    #[kani::proof]
    #[kani::unwind(4)]
    fn law6c_oracle_disjoint_turn_parts_split_partial_peer() {
        let h = KaniHasher::<3, 2>;
        let v_a0: u8 = kani::any();
        let v_b0: u8 = kani::any();
        let v_b1: u8 = kani::any();
        let st_a: u8 = kani::any();
        let st_b: u8 = kani::any();
        kani::assume(v_a0 < 3 && v_b0 < 3 && v_b1 < 3);
        kani::assume(st_a >= 1 && st_a <= 3 && st_b >= 1 && st_b <= 3);

        let id_a0 = make_id(1, 1);
        let id_b0 = make_id(1, 3);
        let id_b1 = make_id(1, 5);

        let mut a = CoreState::empty(true);
        write_turn_part(&mut a, id_a0, 0, 0, v_a0, Some(st_a), &h);

        let mut b = CoreState::empty(true);
        write_turn_part(&mut b, id_b0, 0, 0, v_b0, Some(st_b), &h);
        write_turn_part(&mut b, id_b1, 0, 1, v_b1, Some(st_b), &h);

        let mut e1 = Envelope::empty();
        e1.records.insert(id_b0, b.records[&id_b0].clone());
        let mut e2 = Envelope::empty();
        e2.records.insert(id_b1, b.records[&id_b1].clone());

        let oracle = merge_states(&a, &b, NOW_MS, &h);
        let s_12 = apply_envelope(&apply_envelope(&a, &e1, NOW_MS, &h), &e2, NOW_MS, &h);
        let s_21 = apply_envelope(&apply_envelope(&a, &e2, NOW_MS, &h), &e1, NOW_MS, &h);

        assert_eq!(s_12.records, oracle.records);
        assert_eq!(s_21.records, oracle.records);
        assert!(oracle
            .records
            .values()
            .any(|r| r.turn == Some(0) && r.part == 0));
        assert!(oracle
            .records
            .values()
            .any(|r| r.turn == Some(0) && r.part == 1));
    }

    /// **Law 6c-ii (Disjoint turn-part 2-envelope split — peer holds BOTH parts
    /// under competing ids where `id_a0 < id_b0` and `id_a1 > id_b1`, `RB-021.4` item 4):**
    #[kani::proof]
    #[kani::unwind(5)]
    fn law6c_oracle_disjoint_turn_parts_split_competing_peer() {
        let h = KaniHasher::<4, 2>;
        let v_a0: u8 = kani::any();
        let v_a1: u8 = kani::any();
        let v_b0: u8 = kani::any();
        let v_b1: u8 = kani::any();
        let st_a: u8 = kani::any();
        let st_b: u8 = kani::any();
        kani::assume(v_a0 < 3 && v_a1 < 3 && v_b0 < 3 && v_b1 < 3);
        kani::assume(st_a >= 1 && st_a <= 3 && st_b >= 1 && st_b <= 3);

        let id_a0 = make_id(1, 1);
        let id_b0 = make_id(1, 3);
        let id_b1 = make_id(1, 5);
        let id_a1 = make_id(1, 7);

        let mut a = CoreState::empty(true);
        write_turn_part(&mut a, id_a0, 0, 0, v_a0, Some(st_a), &h);
        write_turn_part(&mut a, id_a1, 0, 1, v_a1, Some(st_a), &h);

        let mut b = CoreState::empty(true);
        write_turn_part(&mut b, id_b0, 0, 0, v_b0, Some(st_b), &h);
        write_turn_part(&mut b, id_b1, 0, 1, v_b1, Some(st_b), &h);

        let mut e1 = Envelope::empty();
        e1.records.insert(id_b0, b.records[&id_b0].clone());
        let mut e2 = Envelope::empty();
        e2.records.insert(id_b1, b.records[&id_b1].clone());

        let oracle = merge_states(&a, &b, NOW_MS, &h);
        let s_12 = apply_envelope(&apply_envelope(&a, &e1, NOW_MS, &h), &e2, NOW_MS, &h);
        let s_21 = apply_envelope(&apply_envelope(&a, &e2, NOW_MS, &h), &e1, NOW_MS, &h);

        assert_eq!(s_12.records, oracle.records);
        assert_eq!(s_21.records, oracle.records);
        assert!(oracle
            .records
            .values()
            .any(|r| r.turn == Some(0) && r.part == 0));
        assert!(oracle
            .records
            .values()
            .any(|r| r.turn == Some(0) && r.part == 1));
    }
}

#[cfg(test)]
mod sanity {
    use super::*;

    const NOW_MS: u8 = 100;

    #[test]
    fn exhaustive_law1c_essence_324() {
        let h = KaniHasherHist::<3, 3>;
        let mut s0 = CoreState::empty(true);
        let mut e0 = CoreRecord::minimal(
            make_id(0, 1),
            CoreKind::Essence,
            0,
            KaniPayload::new(0, 0, 0),
        );
        e0.status = Some(CoreStatus::Other(0));
        stamp_new(&mut e0, 0, &h);
        s0.records.insert(e0.id, e0);

        for val_a in 0..3u8 {
            for val_b in 0..3u8 {
                for res_a in [false, true] {
                    for res_b in [false, true] {
                        for st_a in 1..=3u8 {
                            for st_b in 1..=3u8 {
                                let mut a = s0.clone();
                                causal_edit_essence(
                                    &mut a,
                                    make_id(0, 1),
                                    Some(val_a),
                                    res_a,
                                    st_a,
                                    &h,
                                );
                                let mut b = s0.clone();
                                causal_edit_essence(
                                    &mut b,
                                    make_id(0, 1),
                                    Some(val_b),
                                    res_b,
                                    st_b,
                                    &h,
                                );
                                let ab = merge_states(&a, &b, NOW_MS, &h);
                                let ba = merge_states(&b, &a, NOW_MS, &h);
                                assert_eq!(
                                    ab.records, ba.records,
                                    "law1c mismatch for val_a={val_a} val_b={val_b} res_a={res_a} res_b={res_b} st_a={st_a} st_b={st_b}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn exhaustive_law1_law2_law3_law4_law5_law6_capacities() {
        // Law 1a edits
        {
            let h = KaniHasher::<4, 3>;
            let mut s0 = CoreState::empty(true);
            let mut f1 =
                CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
            stamp_new(&mut f1, 0, &h);
            s0.records.insert(f1.id, f1);
            let mut f2 =
                CoreRecord::minimal(make_id(0, 2), CoreKind::Fact, 0, KaniPayload::new(1, 0, 0));
            stamp_new(&mut f2, 0, &h);
            s0.records.insert(f2.id, f2);
            let f_old =
                CoreRecord::minimal(make_id(0, 3), CoreKind::Fact, 0, KaniPayload::new(2, 0, 0));
            s0.records.insert(f_old.id, f_old);
            for val_a1 in 0..3u8 {
                for val_a2 in 0..3u8 {
                    for val_b in 0..3u8 {
                        for st_b in 1..=3u8 {
                            let mut r_a1 = s0.clone();
                            causal_edit_fact(&mut r_a1, make_id(0, 1), val_a1, 1, &h);
                            let e_a1 = export_envelope(&r_a1, &s0, &h);
                            let mut r_a2 = r_a1.clone();
                            causal_edit_fact(&mut r_a2, make_id(0, 3), val_a2, 2, &h);
                            let e_a2 = export_envelope(&r_a2, &r_a1, &h);
                            let mut r_b = s0.clone();
                            causal_edit_fact(&mut r_b, make_id(0, 1), val_b, st_b, &h);
                            let e_b = export_envelope(&r_b, &s0, &h);
                            let s0_a1 = apply_envelope(&s0, &e_a1, NOW_MS, &h);
                            let s_1 = apply_envelope(
                                &apply_envelope(&s0_a1, &e_a2, NOW_MS, &h),
                                &e_b,
                                NOW_MS,
                                &h,
                            );
                            let s_2 = apply_envelope(
                                &apply_envelope(
                                    &apply_envelope(&s0, &e_b, NOW_MS, &h),
                                    &e_a1,
                                    NOW_MS,
                                    &h,
                                ),
                                &e_a2,
                                NOW_MS,
                                &h,
                            );
                            let s_3 = apply_envelope(
                                &apply_envelope(&s0_a1, &e_b, NOW_MS, &h),
                                &e_a2,
                                NOW_MS,
                                &h,
                            );
                            assert_eq!(s_1.records, s_2.records);
                            assert_eq!(s_1.records, s_3.records);
                        }
                    }
                }
            }
        }
        // Law 2b keyed
        {
            let h = KaniHasher::<4, 4>;
            let mut s0 = CoreState::empty(true);
            let mut k0 =
                CoreRecord::minimal(make_id(0, 1), CoreKind::Fact, 0, KaniPayload::new(0, 0, 0));
            k0.slot = Some(0);
            stamp_new(&mut k0, 0, &h);
            s0.records.insert(k0.id, k0);
            for val_a in 0..3u8 {
                for val_b in 0..3u8 {
                    for val_c in 0..3u8 {
                        for st_a in 1..=3u8 {
                            for st_b in 1..=3u8 {
                                for st_c in 1..=3u8 {
                                    let mut a = s0.clone();
                                    let mut b = s0.clone();
                                    let mut c = s0.clone();
                                    causal_write_keyed(
                                        &mut a,
                                        0,
                                        make_id(st_a, 2),
                                        val_a,
                                        st_a,
                                        false,
                                        &h,
                                    );
                                    causal_write_keyed(
                                        &mut b,
                                        0,
                                        make_id(st_b, 3),
                                        val_b,
                                        st_b,
                                        false,
                                        &h,
                                    );
                                    causal_write_keyed(
                                        &mut c,
                                        0,
                                        make_id(st_c, 4),
                                        val_c,
                                        st_c,
                                        false,
                                        &h,
                                    );
                                    let ab_c = merge_states(
                                        &merge_states(&a, &b, NOW_MS, &h),
                                        &c,
                                        NOW_MS,
                                        &h,
                                    );
                                    let a_bc = merge_states(
                                        &a,
                                        &merge_states(&b, &c, NOW_MS, &h),
                                        NOW_MS,
                                        &h,
                                    );
                                    assert_eq!(ab_c.records, a_bc.records);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
