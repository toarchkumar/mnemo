//! v0.22.0 step 1 (`REV-020.1`, `RB-021.4`, `RB-021.6`): zero-dependency pure
//! merge and sync-replay transition core.
//!
//! This module depends **only** on `core` and `std` — no I/O, no wall clock,
//! no randomness, no `sha2`, no `serde_json`, no `rmp_serde`, and no `zstd`.
//!
//! All collections are parameterized through [`PureList`] on [`PureHasher`]:
//! - Production (`crate::sync::ProdHasher`) binds [`PureList`] to unbounded
//!   heap `Vec<T>` and real SHA-256 hashing.
//! - Standalone Kani verification (`mnemo/kani/`) compiles this file directly
//!   and binds [`PureList`] to stack-allocated [`FixedVec`] with an injective
//!   bit-packing hasher so CBMC verifies Laws 1–6 with zero heap-pointer
//!   aliasing blowup.

use core::cmp::Ordering;
use core::fmt::Debug;
use core::marker::PhantomData;
use core::ops::Index;

/// Bit 62 marks a `_mnemo.ver` hash synthesized by a merge rather than a
/// direct write (matches `store::records::VER_MERGED`).
pub const VER_MERGED: u64 = 1 << 62;

/// Maximum number of `(stamp, ver)` ancestor entries retained in
/// `_mnemo.hlc_prev` (matches `memory::HLC_PREV_KEEP`).
pub const HLC_PREV_KEEP: usize = 8;

/// Retention window for acked messages before compaction/merge drops them
/// (matches `memory::MESSAGE_ACKED_KEEP_SECS`).
pub const MESSAGE_ACKED_KEEP_SECS: i64 = 30 * 86_400;

/// One concurrent version head tracked in `_mnemo.merge_heads`:
/// `(stamp, version_hash, group_hash)`.
pub type Head<H> = (
    <H as PureHasher>::Stamp,
    <H as PureHasher>::Ver,
    <H as PureHasher>::GroupHash,
);

/// One `(stamp, version_hash)` ancestor pair tracked in `_mnemo.hlc_prev`.
pub type Pair<H> = (<H as PureHasher>::Stamp, <H as PureHasher>::Ver);

/// Abstract growable-or-bounded sequence backing all maps, sets, and lists in
/// the pure transition core.
pub trait PureList<T>: Clone + Debug + PartialEq + Eq + PartialOrd + Ord {
    /// Create an empty list.
    fn new() -> Self;
    /// Create an empty list with a capacity hint.
    fn with_capacity(cap: usize) -> Self;
    /// Number of elements.
    fn len(&self) -> usize;
    /// Whether the list is empty.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Remove all elements.
    fn clear(&mut self);
    /// Append an element.
    fn push(&mut self, val: T);
    /// Remove and return the last element.
    fn pop(&mut self) -> Option<T>;
    /// Borrow element at `idx`.
    fn get(&self, idx: usize) -> Option<&T>;
    /// Mutably borrow element at `idx`.
    fn get_mut(&mut self, idx: usize) -> Option<&mut T>;
    /// Directly borrow element at `idx`, panicking if out of bounds.
    ///
    /// Unlike `get(idx).expect(...)`, this avoids constructing a nullable
    /// `Option<&T>` pointer in CBMC when `len` is symbolic.
    fn at(&self, idx: usize) -> &T {
        self.get(idx).expect("in bounds")
    }
    /// Directly mutably borrow element at `idx`, panicking if out of bounds.
    fn at_mut(&mut self, idx: usize) -> &mut T {
        self.get_mut(idx).expect("in bounds")
    }
    /// Swap elements at indices `a` and `b`.
    fn swap(&mut self, a: usize, b: usize);
    /// Insert `val` at `idx`, shifting subsequent elements right by one.
    fn insert_at(&mut self, idx: usize, val: T);
    /// Remove and return the element at `idx`, shifting subsequent elements
    /// left by one.
    fn remove_at(&mut self, idx: usize) -> T;
    /// Retain only elements matching `f`, preserving order.
    fn retain_where(&mut self, f: impl FnMut(&T) -> bool);
}

impl<T: Default + Clone + Debug + PartialEq + Eq + PartialOrd + Ord> PureList<T> for Vec<T> {
    fn new() -> Self {
        Vec::new()
    }
    fn with_capacity(cap: usize) -> Self {
        Vec::with_capacity(cap)
    }
    fn len(&self) -> usize {
        Vec::len(self)
    }
    fn clear(&mut self) {
        Vec::clear(self);
    }
    fn push(&mut self, val: T) {
        Vec::push(self, val);
    }
    fn pop(&mut self) -> Option<T> {
        Vec::pop(self)
    }
    fn get(&self, idx: usize) -> Option<&T> {
        self.as_slice().get(idx)
    }
    fn get_mut(&mut self, idx: usize) -> Option<&mut T> {
        self.as_mut_slice().get_mut(idx)
    }
    fn at(&self, idx: usize) -> &T {
        &self.as_slice()[idx]
    }
    fn at_mut(&mut self, idx: usize) -> &mut T {
        &mut self.as_mut_slice()[idx]
    }
    fn swap(&mut self, a: usize, b: usize) {
        self.as_mut_slice().swap(a, b);
    }
    fn insert_at(&mut self, idx: usize, val: T) {
        Vec::insert(self, idx, val);
    }
    fn remove_at(&mut self, idx: usize) -> T {
        Vec::remove(self, idx)
    }
    fn retain_where(&mut self, f: impl FnMut(&T) -> bool) {
        self.retain(f);
    }
}

/// Zero-sized always-empty [`PureList`] for bounded Kani proofs over record
/// families that never populate `status_history`, `seen_by`, or `ready_seen_by`.
///
/// Eliminates all field-sensitivity and loop-unwinding overhead for unused
/// per-record collections while preserving identical semantics (`len == 0`).
#[derive(Debug)]
pub struct EmptyList<T>(PhantomData<T>);

impl<T> Clone for EmptyList<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for EmptyList<T> {}

impl<T> Default for EmptyList<T> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<T> PartialEq for EmptyList<T> {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl<T> Eq for EmptyList<T> {}

impl<T> PartialOrd for EmptyList<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<T> Ord for EmptyList<T> {
    fn cmp(&self, _other: &Self) -> Ordering {
        Ordering::Equal
    }
}

impl<T: Default + Clone + Debug + PartialEq + Eq + PartialOrd + Ord> PureList<T> for EmptyList<T> {
    fn new() -> Self {
        Self(PhantomData)
    }
    fn with_capacity(_cap: usize) -> Self {
        Self(PhantomData)
    }
    fn len(&self) -> usize {
        0
    }
    fn clear(&mut self) {}
    fn push(&mut self, _val: T) {
        panic!("EmptyList capacity exceeded");
    }
    fn pop(&mut self) -> Option<T> {
        None
    }
    fn get(&self, _idx: usize) -> Option<&T> {
        None
    }
    fn get_mut(&mut self, _idx: usize) -> Option<&mut T> {
        None
    }
    fn at(&self, _idx: usize) -> &T {
        panic!("EmptyList index out of bounds")
    }
    fn at_mut(&mut self, _idx: usize) -> &mut T {
        panic!("EmptyList index out of bounds")
    }
    fn swap(&mut self, _a: usize, _b: usize) {}
    fn insert_at(&mut self, _idx: usize, _val: T) {
        panic!("EmptyList capacity exceeded");
    }
    fn remove_at(&mut self, _idx: usize) -> T {
        panic!("EmptyList index out of bounds");
    }
    fn retain_where(&mut self, _f: impl FnMut(&T) -> bool) {}
}

/// 100% safe, stack-allocated, fixed-capacity list for bounded Kani proofs.
///
/// Uses `[const { None }; N]` so empty lists are zero-cost constants in CBMC
/// without invoking `Default::default()` in a runtime loop.
#[derive(Copy, Debug)]
pub struct FixedVec<T, const N: usize> {
    slots: [Option<T>; N],
    len: u8,
}

impl<T: Clone, const N: usize> Clone for FixedVec<T, N> {
    fn clone(&self) -> Self {
        let mut out = Self {
            slots: [const { None }; N],
            len: self.len,
        };
        let mut i = 0;
        let len = (self.len as usize).min(N);
        while i < len {
            out.slots[i] = self.slots[i].clone();
            i += 1;
        }
        out
    }
}

impl<T, const N: usize> Default for FixedVec<T, N> {
    fn default() -> Self {
        Self {
            slots: [const { None }; N],
            len: 0,
        }
    }
}

impl<T: PartialEq, const N: usize> PartialEq for FixedVec<T, N> {
    fn eq(&self, other: &Self) -> bool {
        if self.len != other.len {
            return false;
        }
        let mut i = 0;
        let len = (self.len as usize).min(N);
        while i < len {
            if self.slots[i] != other.slots[i] {
                return false;
            }
            i += 1;
        }
        true
    }
}

impl<T: Eq, const N: usize> Eq for FixedVec<T, N> {}

impl<T: Ord, const N: usize> PartialOrd for FixedVec<T, N> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<T: Ord, const N: usize> Ord for FixedVec<T, N> {
    fn cmp(&self, other: &Self) -> Ordering {
        let min_len = (self.len.min(other.len) as usize).min(N);
        let mut i = 0;
        while i < min_len {
            let ord = self.slots[i].cmp(&other.slots[i]);
            if ord != Ordering::Equal {
                return ord;
            }
            i += 1;
        }
        self.len.cmp(&other.len)
    }
}

impl<T: Default + Clone + Debug + PartialEq + Eq + PartialOrd + Ord, const N: usize> PureList<T>
    for FixedVec<T, N>
{
    fn new() -> Self {
        Self::default()
    }
    fn with_capacity(_cap: usize) -> Self {
        Self::default()
    }
    fn len(&self) -> usize {
        let l = self.len as usize;
        if l <= N {
            l
        } else {
            N
        }
    }
    fn clear(&mut self) {
        self.len = 0;
    }
    fn push(&mut self, val: T) {
        let len = self.len as usize;
        assert!(len < N && N <= 255, "FixedVec capacity exceeded");
        self.slots[len] = Some(val);
        self.len += 1;
    }
    fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            None
        } else {
            self.len -= 1;
            self.slots[self.len as usize].take()
        }
    }
    fn get(&self, idx: usize) -> Option<&T> {
        if idx < self.len as usize {
            self.slots[idx].as_ref()
        } else {
            None
        }
    }
    fn get_mut(&mut self, idx: usize) -> Option<&mut T> {
        if idx < self.len as usize {
            self.slots[idx].as_mut()
        } else {
            None
        }
    }
    fn at(&self, idx: usize) -> &T {
        assert!(
            idx < self.len as usize && idx < N,
            "FixedVec index out of bounds"
        );
        match &self.slots[idx] {
            Some(v) => v,
            None => panic!("FixedVec slot uninitialized"),
        }
    }
    fn at_mut(&mut self, idx: usize) -> &mut T {
        assert!(
            idx < self.len as usize && idx < N,
            "FixedVec index out of bounds"
        );
        match &mut self.slots[idx] {
            Some(v) => v,
            None => panic!("FixedVec slot uninitialized"),
        }
    }
    fn swap(&mut self, a: usize, b: usize) {
        if a != b {
            let tmp = self.slots[a].take();
            self.slots[a] = self.slots[b].take();
            self.slots[b] = tmp;
        }
    }
    fn insert_at(&mut self, idx: usize, val: T) {
        let len = (self.len as usize).min(N);
        assert!(
            idx <= len && len < N && N <= 255,
            "FixedVec capacity exceeded"
        );
        let mut k = N;
        while k > 1 {
            k -= 1;
            if k > idx && k <= len {
                self.slots[k] = self.slots[k - 1].clone();
            } else if k == idx {
                self.slots[k] = Some(val.clone());
            }
        }
        if idx == 0 {
            self.slots[0] = Some(val);
        }
        self.len = (len + 1) as u8;
    }
    fn remove_at(&mut self, idx: usize) -> T {
        let len = (self.len as usize).min(N);
        assert!(idx < len && len <= N, "FixedVec index out of bounds");
        let mut removed = None;
        let mut i = 0;
        while i < N {
            if i == idx {
                removed = self.slots[i].take();
                break;
            }
            i += 1;
        }
        let mut k = 0;
        while k + 1 < N {
            if k >= idx && k + 1 < len {
                self.slots[k] = self.slots[k + 1].take();
            }
            k += 1;
        }
        self.len = (len - 1) as u8;
        removed.expect("FixedVec slot uninitialized")
    }
    fn retain_where(&mut self, mut f: impl FnMut(&T) -> bool) {
        let mut write = 0usize;
        let mut read = 0usize;
        let len = (self.len as usize).min(N);
        while read < len {
            let keep = self.slots[read].as_ref().is_some_and(&mut f);
            if keep {
                if write != read {
                    self.slots[write] = self.slots[read].clone();
                }
                write += 1;
            }
            read += 1;
        }
        self.len = write as u8;
    }
}

/// Index-based iterator over any [`PureList`].
pub struct ListIter<'a, T, L> {
    list: &'a L,
    idx: usize,
    _marker: PhantomData<T>,
}

impl<'a, T: 'a, L: PureList<T>> Iterator for ListIter<'a, T, L> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.list.get(self.idx)?;
        self.idx += 1;
        Some(item)
    }
}

/// Deterministic, 100% safe, sorted key-value map backed by any [`PureList`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct OrdMap<K, V, L> {
    entries: L,
    _marker: PhantomData<(K, V)>,
}

impl<K: Clone, V: Clone, L: Copy> Copy for OrdMap<K, V, L> {}

impl<K, V, L: PureList<(K, V)>> Default for OrdMap<K, V, L> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V, L: PureList<(K, V)>> OrdMap<K, V, L> {
    /// Create an empty map.
    pub fn new() -> Self {
        Self {
            entries: L::new(),
            _marker: PhantomData,
        }
    }

    /// Create an empty map with a capacity hint.
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            entries: L::with_capacity(cap),
            _marker: PhantomData,
        }
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the map is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Remove all entries.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Borrow the `(K, V)` entry at sorted index `idx`.
    pub fn get_index(&self, idx: usize) -> Option<&(K, V)> {
        self.entries.get(idx)
    }

    /// Mutably borrow the `(K, V)` entry at sorted index `idx`.
    pub fn get_index_mut(&mut self, idx: usize) -> Option<&mut (K, V)> {
        self.entries.get_mut(idx)
    }

    /// Directly borrow the `(K, V)` entry at sorted index `idx`.
    pub fn at(&self, idx: usize) -> &(K, V) {
        self.entries.at(idx)
    }

    /// Directly mutably borrow the `(K, V)` entry at sorted index `idx`.
    pub fn at_mut(&mut self, idx: usize) -> &mut (K, V) {
        self.entries.at_mut(idx)
    }

    /// Iterate over `(&K, &V)` in ascending key order.
    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        ListIter {
            list: &self.entries,
            idx: 0,
            _marker: PhantomData,
        }
        .map(|(k, v)| (k, v))
    }

    /// Iterate over keys in ascending order.
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.iter().map(|(k, _)| k)
    }

    /// Iterate over values in ascending key order.
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.iter().map(|(_, v)| v)
    }
}

impl<K: Ord, V, L: PureList<(K, V)>> OrdMap<K, V, L> {
    fn find_slot(&self, key: &K) -> Result<usize, usize> {
        let mut i = 0;
        let len = self.entries.len();
        while i < len {
            let entry = self.entries.at(i);
            match entry.0.cmp(key) {
                Ordering::Less => i += 1,
                Ordering::Equal => return Ok(i),
                Ordering::Greater => return Err(i),
            }
        }
        Err(i)
    }

    /// Whether `key` is present.
    pub fn contains_key(&self, key: &K) -> bool {
        self.find_slot(key).is_ok()
    }

    /// Look up `key`.
    pub fn get(&self, key: &K) -> Option<&V> {
        self.find_slot(key)
            .ok()
            .and_then(|i| self.entries.get(i).map(|(_, v)| v))
    }

    /// Mutably look up `key`.
    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let idx = self.find_slot(key).ok()?;
        self.entries.get_mut(idx).map(|(_, v)| v)
    }

    /// Append `(key, value)` where `key` is strictly greater than all existing
    /// keys (checked by assertion; avoids `find_slot` and shifting).
    pub(crate) fn push_sorted(&mut self, key: K, value: V) {
        let len = self.entries.len();
        assert!(
            len == 0 || self.entries.at(len - 1).0 < key,
            "OrdMap::push_sorted key must be strictly ascending"
        );
        self.entries.push((key, value));
    }

    /// Insert `(key, value)`, returning the previous value if `key` existed.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        match self.find_slot(&key) {
            Ok(i) => Some(core::mem::replace(&mut self.entries.at_mut(i).1, value)),
            Err(i) => {
                self.entries.insert_at(i, (key, value));
                None
            }
        }
    }

    /// Remove `key`, returning its value if present.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        match self.find_slot(key) {
            Ok(i) => Some(self.entries.remove_at(i).1),
            Err(_) => None,
        }
    }

    /// Look up or insert `key` with `f()`.
    pub fn entry_or_insert_with(&mut self, key: K, f: impl FnOnce() -> V) -> &mut V {
        let idx = match self.find_slot(&key) {
            Ok(i) => i,
            Err(i) => {
                self.entries.insert_at(i, (key, f()));
                i
            }
        };
        &mut self.entries.at_mut(idx).1
    }

    /// Look up or insert `key` with `V::default()`.
    pub fn entry_or_default(&mut self, key: K) -> &mut V
    where
        V: Default,
    {
        self.entry_or_insert_with(key, V::default)
    }
}

impl<K: Ord, V, L: PureList<(K, V)>> Index<&K> for OrdMap<K, V, L> {
    type Output = V;

    fn index(&self, key: &K) -> &V {
        self.get(key).expect("key not found in OrdMap")
    }
}

/// Deterministic, 100% safe, sorted set backed by any [`PureList`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct OrdSet<K, L> {
    items: L,
    _marker: PhantomData<K>,
}

impl<K: Clone, L: Copy> Copy for OrdSet<K, L> {}

impl<K, L: PureList<K>> Default for OrdSet<K, L> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, L: PureList<K>> OrdSet<K, L> {
    /// Create an empty set.
    pub fn new() -> Self {
        Self {
            items: L::new(),
            _marker: PhantomData,
        }
    }

    /// Create an empty set with a capacity hint.
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            items: L::with_capacity(cap),
            _marker: PhantomData,
        }
    }

    /// Number of items.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the set is empty.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Remove all items.
    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// Borrow item at sorted index `idx`.
    pub fn get_index(&self, idx: usize) -> Option<&K> {
        self.items.get(idx)
    }

    /// Directly borrow item at sorted index `idx`.
    pub fn at(&self, idx: usize) -> &K {
        self.items.at(idx)
    }

    /// Iterate over items in ascending order.
    pub fn iter(&self) -> ListIter<'_, K, L> {
        ListIter {
            list: &self.items,
            idx: 0,
            _marker: PhantomData,
        }
    }

    /// Remove and return the smallest item.
    pub fn pop_first(&mut self) -> Option<K> {
        if self.items.is_empty() {
            None
        } else {
            Some(self.items.remove_at(0))
        }
    }

    /// Retain only items matching `f`.
    pub fn retain(&mut self, f: impl FnMut(&K) -> bool) {
        self.items.retain_where(f);
    }
}

impl<K: Ord, L: PureList<K>> OrdSet<K, L> {
    fn find_slot(&self, item: &K) -> Result<usize, usize> {
        let mut i = 0;
        let len = self.items.len();
        while i < len {
            let cur = self.items.at(i);
            match cur.cmp(item) {
                Ordering::Less => i += 1,
                Ordering::Equal => return Ok(i),
                Ordering::Greater => return Err(i),
            }
        }
        Err(i)
    }

    /// Create a singleton set.
    pub fn singleton(item: K) -> Self {
        let mut s = Self::new();
        s.items.push(item);
        s
    }

    /// Whether `item` is in the set.
    pub fn contains(&self, item: &K) -> bool {
        self.find_slot(item).is_ok()
    }

    /// Append `item` where `item` is strictly greater than all existing items
    /// (checked by assertion; avoids `find_slot` and shifting).
    pub(crate) fn push_sorted(&mut self, item: K) {
        let len = self.items.len();
        assert!(
            len == 0 || *self.items.at(len - 1) < item,
            "OrdSet::push_sorted item must be strictly ascending"
        );
        self.items.push(item);
    }

    /// Insert `item`, returning `true` if newly added.
    pub fn insert(&mut self, item: K) -> bool {
        match self.find_slot(&item) {
            Ok(_) => false,
            Err(i) => {
                self.items.insert_at(i, item);
                true
            }
        }
    }

    /// Remove `item`, returning `true` if present.
    pub fn remove(&mut self, item: &K) -> bool {
        match self.find_slot(item) {
            Ok(i) => {
                let _ = self.items.remove_at(i);
                true
            }
            Err(_) => false,
        }
    }
}

/// Record kind classified from decoded `_mnemo.kind`, matching `merge::Kind`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum CoreKind {
    /// Regular (or keyed) fact memory.
    #[default]
    Fact,
    /// Self-describing brain manifest.
    Manifest,
    /// Thread archive turn (or part of a chunked turn).
    Turn,
    /// Essence item (`state`, `next`, `decisions`, `open`, `timeline`).
    Essence,
    /// Coordination task.
    Task,
    /// Review finding.
    Finding,
    /// Agent-to-agent message.
    Message,
    /// Claims and presence: kept from the first input (local side) only.
    Local,
    /// Delete tombstone.
    Tombstone,
    /// Thread links and other engine records.
    Engine,
}

/// Three-state representation of `_mnemo.merge_linked`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum MergeLinked<Id> {
    /// Key is absent: `_mnemo.supersedes` is the link the write itself made.
    #[default]
    Absent,
    /// Key is `null`: the write had no predecessor, and a merge linked it.
    UnlinkedNull,
    /// Key is a ULID: the version the write itself superseded before relinking.
    LinkedTo(Id),
}

/// Three-state representation of `_mnemo.tombstone_supersedes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum TombstoneSupersedes<Id> {
    /// Key is absent on the tombstone (older tombstone or unkeyed delete).
    #[default]
    Absent,
    /// Key is `null` (the deleted keyed version was the root of its slot).
    NoneNull,
    /// Key is a ULID (the deleted keyed version superseded this target).
    Target(Id),
}

/// Message delivery progress rank (`None < Sent < Delivered < Seen < Done`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeliveryRank {
    /// Delivery status absent or unrecognized.
    #[default]
    None = 0,
    /// `sent`
    Sent = 1,
    /// `delivered`
    Delivered = 2,
    /// `seen`
    Seen = 3,
    /// `done`
    Done = 4,
}

/// Visibility level mutated by security-finding verification rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum VisibilityTag {
    /// `private`
    Private,
    /// `team`
    Team,
    /// `public`
    Public,
}

/// Typed status representation covering every status value inspected by merge
/// rules while preserving any other domain-specific status value verbatim.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum CoreStatus<E> {
    /// Essence `resolved`.
    #[default]
    Resolved,
    /// Task `done`.
    Done,
    /// Task `queued`.
    Queued,
    /// Task `active`.
    Active,
    /// Finding `verified`.
    Verified,
    /// Message `acked`.
    Acked,
    /// Any other status string/token.
    Other(E),
}

/// One entry in `_mnemo.status_history`, retaining exactly the fields merge
/// inspects plus an opaque tie-breaking identity `tag`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct HistoryEntry<Time, A, T> {
    /// Unix timestamp in seconds (`entry["at"]`).
    pub at: Time,
    /// Canonical entry identity / tie-breaker (`serde_json::to_vec(entry)` in
    /// production; a compact token in Kani).
    pub tag: T,
    /// Whether `entry["from"] != entry["to"]`.
    pub changes_status: bool,
    /// If `entry["to"] == "active"`, the `entry["by"]` agent.
    pub to_active_by: Option<A>,
}

/// Hash, comparison, storage, and domain-type abstraction parameterizing the
/// pure merge and replay transition core (`RB-021.6`).
pub trait PureHasher: Sized + Clone + Debug + PartialEq + Eq + PartialOrd + Ord {
    /// Record identifier (`u128` ULID in production; compact `u16` in Kani).
    type Id: Copy + Default + Ord + Eq + Debug;
    /// HLC / millisecond stamp (`u64` in production; `u8` in Kani).
    type Stamp: Copy + Default + Ord + Eq + Debug;
    /// Version hash with merged-version flag bit (`u64` in production; `u32` in Kani).
    type Ver: Copy + Default + Ord + Eq + Debug;
    /// Conflict-head group hash (`u64` in production; `u8` in Kani).
    type GroupHash: Copy + Default + Ord + Eq + Debug;
    /// Whole-second timestamp / TTL (`i64` in production; `i16` in Kani).
    type Time: Copy + Default + Ord + Eq + Debug;
    /// Access counter (`u64` in production; `u8` in Kani).
    type Count: Copy + Default + Ord + Eq + Debug;
    /// Turn part number (`u64` in production; `u8` in Kani).
    type Part: Copy + Default + Ord + Eq + Debug;
    /// Content-hash digest (`[u8; 32]` in production; `u8` in Kani).
    type Digest: Default + Clone + Ord + Eq + Debug;
    /// Opaque user-visible record payload.
    type Payload: Default + Clone + Ord + Eq + Debug;
    /// Key-slot identifier (`(Option<String>, String)` in production; `u8` in Kani).
    type Slot: Default + Clone + Ord + Eq + Debug;
    /// Thread turn identifier (`(String, String)` in production; `u8` in Kani).
    type Turn: Default + Clone + Ord + Eq + Debug;
    /// Task slug or finding identifier (`String` in production; compact token in Kani).
    type Name: Default + Clone + Ord + Eq + Debug;
    /// Agent identifier (`String` in production; `u8` in Kani).
    type Agent: Default + Clone + Ord + Eq + Debug;
    /// Status-history entry identity (`Vec<u8>` in production; `u8` in Kani).
    type HistoryTag: Default + Clone + Ord + Eq + Debug;
    /// Non-special status value (`String` in production; `u8` in Kani).
    type ExtraStatus: Default + Clone + Ord + Eq + Debug;

    /// Sequence storage for rarely-populated per-record sets/lists
    /// (`status_history`, `seen_by`, `ready_seen_by`; `Vec<T>` in production,
    /// `EmptyList` or `FixedVec` in Kani).
    type TinyList<T: Default + Clone + Debug + PartialEq + Eq + PartialOrd + Ord>: PureList<T>;
    /// Sequence storage for task/finding `_mnemo.merge_status_heads`
    /// (`Vec<T>` in production; `EmptyList` in non-task Kani harnesses).
    type StatusHeadsList<T: Default + Clone + Debug + PartialEq + Eq + PartialOrd + Ord>: PureList<
        T,
    >;
    /// Sequence storage for per-record small sets/lists (`Vec<T>` in
    /// production; [`FixedVec`] in Kani).
    type SmallList<T: Default + Clone + Debug + PartialEq + Eq + PartialOrd + Ord>: PureList<T>;
    /// Sequence storage for state-level maps/lists (`Vec<T>` in production;
    /// [`FixedVec`] in Kani).
    type BigList<T: Default + Clone + Debug + PartialEq + Eq + PartialOrd + Ord>: PureList<T>;

    /// Extract the millisecond timestamp encoded in `id` (top 48 bits of a ULID).
    fn id_timestamp_ms(&self, id: Self::Id) -> Self::Stamp;

    /// Extract the whole-second creation timestamp encoded in `id`.
    fn id_created_secs(&self, id: Self::Id) -> Self::Time;

    /// Convert whole-second timestamp `s` to a comparable millisecond stamp
    /// (`s.max(0) * 1000` in production).
    fn stamp_from_secs(&self, s: Self::Time) -> Self::Stamp;

    /// Convert millisecond stamp `ms` to whole seconds (`(ms / 1000) as i64` in
    /// production).
    fn secs_from_stamp(&self, ms: Self::Stamp) -> Self::Time;

    /// Whether a record created at `created_at` with `ttl` is expired at `now_ms`.
    fn is_expired(&self, created_at: Self::Time, ttl: Self::Time, now_ms: Self::Stamp) -> bool;

    /// Whether an acked message with `acked_at` is past the retention window at `now_ms`.
    fn is_prunable_acked(&self, acked_at: Self::Time, now_ms: Self::Stamp) -> bool;

    /// Whether version hash `v` carries the merged-version flag (`VER_MERGED`).
    fn ver_is_merged(&self, v: Self::Ver) -> bool;

    /// Set the merged-version flag (`VER_MERGED`) on `v`.
    fn ver_mark_merged(&self, v: Self::Ver) -> Self::Ver;

    /// Clear the merged-version flag (`VER_MERGED`) from `v`.
    fn ver_clear_merged(&self, v: Self::Ver) -> Self::Ver;

    /// Hash of all user-visible fields of `rec`.
    fn content_hash(&self, rec: &CoreRecord<Self>) -> Self::Digest;

    /// 62-bit conflict-head group hash:
    /// - For `Essence | Task | Finding`: hash of content text only.
    /// - For all other kinds: top 62 bits of `content_hash`.
    fn group_hash(&self, rec: &CoreRecord<Self>) -> Self::GroupHash;

    /// Deterministic conflict-copy id derived from `(source, digest)`,
    /// preserving the top 48 bits (timestamp) of `source`.
    fn copy_id(&self, source: Self::Id, digest: &Self::Digest) -> Self::Id;

    /// Deterministic tombstone id for an older build's markerless delete of
    /// `target`, preserving the top 48 bits (timestamp) of `target`.
    fn older_delete_id(&self, target: Self::Id) -> Self::Id;

    /// 62-bit version hash of `rec` (excluding `ver`, `hlc_prev`, `accessed_at`,
    /// and `access_count`; bit 62 cleared for [`VER_MERGED`]).
    fn version_hash(&self, rec: &CoreRecord<Self>) -> Self::Ver;

    /// Canonical tie-breaker comparison of `a` and `b` excluding `ver`,
    /// `hlc_prev`, `accessed_at`, and `access_count` (`core_bytes` order).
    fn core_cmp(&self, a: &CoreRecord<Self>, b: &CoreRecord<Self>) -> Ordering;

    /// Whether `a` and `b` have identical core fields (equivalent to
    /// `self.core_cmp(a, b) == Ordering::Equal`).
    fn same_core(&self, a: &CoreRecord<Self>, b: &CoreRecord<Self>) -> bool {
        self.core_cmp(a, b) == Ordering::Equal
    }

    /// Whether `a` and `b` are identical excluding `accessed_at` and
    /// `access_count`.
    fn same_record(&self, a: &CoreRecord<Self>, b: &CoreRecord<Self>) -> bool;

    /// Construct the disambiguated rename `<canon>-merge-<n>` (`n >= 2`).
    fn merge_rename(&self, canon: &Self::Name, n: u32) -> Self::Name;

    /// Synthetic empty payload for a markerless-delete tombstone.
    fn empty_tombstone_payload(&self) -> Self::Payload;

    /// Strip non-visible fields from `cand`'s payload when building a conflict
    /// copy.
    fn copy_payload(&self, cand: &Self::Payload) -> Self::Payload;
}

/// Status-change key `(at, tag)` stored inside `_mnemo.merge_status_heads`.
pub type StatusChangeKey<H> = (<H as PureHasher>::Time, <H as PureHasher>::HistoryTag);
/// Per-head entry stored in `_mnemo.merge_status_heads`: `(status, status_changes)`.
pub type StatusHeadEntry<H> = (
    CoreStatus<<H as PureHasher>::ExtraStatus>,
    TinySet<H, StatusChangeKey<H>>,
);
/// Alias for a task/finding's surviving mover-head status map (`_mnemo.merge_status_heads`).
pub type StatusHeads<H> = OrdMap<
    Pair<H>,
    StatusHeadEntry<H>,
    <H as PureHasher>::StatusHeadsList<(Pair<H>, StatusHeadEntry<H>)>,
>;
/// Alias for a record's status-history list.
pub type StatusHistory<H> = <H as PureHasher>::TinyList<
    HistoryEntry<<H as PureHasher>::Time, <H as PureHasher>::Agent, <H as PureHasher>::HistoryTag>,
>;
/// Alias for a sorted set stored in `H::TinyList`.
pub type TinySet<H, K> = OrdSet<K, <H as PureHasher>::TinyList<K>>;
/// Alias for a sorted set stored in `H::SmallList`.
pub type SmallSet<H, K> = OrdSet<K, <H as PureHasher>::SmallList<K>>;
/// Alias for a sorted set stored in `H::BigList`.
pub type BigSet<H, K> = OrdSet<K, <H as PureHasher>::BigList<K>>;
/// Alias for a sorted map stored in `H::BigList`.
pub type BigMap<H, K, V> = OrdMap<K, V, <H as PureHasher>::BigList<(K, V)>>;
/// Alias for a sorted map stored in `H::SmallList`.
pub type SmallMap<H, K, V> = OrdMap<K, V, <H as PureHasher>::SmallList<(K, V)>>;

/// Complete merge-relevant representation of a single record.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CoreRecord<H: PureHasher> {
    /// Record ULID as raw `u128`.
    pub id: H::Id,
    /// Decoded record kind.
    pub kind: CoreKind,
    /// Creation timestamp (seconds).
    pub created_at: H::Time,
    /// Last access timestamp (seconds).
    pub accessed_at: H::Time,
    /// Access counter.
    pub access_count: H::Count,
    /// Optional TTL in seconds (`is_expired` compares `now_s - created_at >= ttl`).
    pub ttl_secs: Option<H::Time>,
    /// Opaque user-visible payload.
    pub payload: H::Payload,

    // --- Clock & version metadata ---
    /// `_mnemo.hlc`
    pub hlc: Option<H::Stamp>,
    /// `_mnemo.first_hlc`
    pub first_hlc: Option<H::Stamp>,
    /// `_mnemo.updated_at`
    pub updated_at: Option<H::Time>,
    /// `_mnemo.ver`
    pub ver: Option<H::Ver>,
    /// `_mnemo.hlc_prev` (capped to [`HLC_PREV_KEEP`] largest pairs).
    pub hlc_prev: SmallSet<H, Pair<H>>,

    // --- Key-slot & supersession metadata ---
    /// Key slot `(scope_owner, key)` if `_mnemo.key` is set.
    pub slot: Option<H::Slot>,
    /// `_mnemo.supersedes`
    pub supersedes: Option<H::Id>,
    /// `_mnemo.superseded_by`
    pub superseded_by: Option<H::Id>,
    /// `_mnemo.invalid_at`
    pub invalid_at: Option<H::Time>,
    /// `_mnemo.merge_linked`
    pub merge_linked: MergeLinked<H::Id>,
    /// `_mnemo.merge_settled`
    pub merge_settled: bool,

    // --- Conflict & head metadata ---
    /// `_mnemo.merge_conflict`
    pub merge_conflict: bool,
    /// `_mnemo.merge_source`
    pub merge_source: Option<H::Id>,
    /// `_mnemo.merge_heads`
    pub merge_heads: SmallSet<H, Head<H>>,
    /// `_mnemo.merge_status_conflict`
    pub merge_status_conflict: bool,
    /// `_mnemo.merge_status_heads`
    pub merge_status_heads: StatusHeads<H>,

    // --- Tombstone metadata ---
    /// `_mnemo.tombstone_of`
    pub tombstone_of: Option<H::Id>,
    /// `_mnemo.tombstone_key` + `_mnemo.tombstone_owner`
    pub tombstone_key: Option<H::Slot>,
    /// `_mnemo.tombstone_thread` + `_mnemo.tombstone_turn`
    pub tombstone_thread_turn: Option<H::Turn>,
    /// `_mnemo.tombstone_supersedes`
    pub tombstone_supersedes: TombstoneSupersedes<H::Id>,
    /// `_mnemo.tombstone_after`
    pub tombstone_after: Option<H::Id>,

    // --- Turn metadata ---
    /// `(_mnemo.thread, _mnemo.turn_id)`
    pub turn: Option<H::Turn>,
    /// `_mnemo.part` (defaults to `0`).
    pub part: H::Part,

    // --- Status & coordination metadata ---
    /// `_mnemo.status`
    pub status: Option<CoreStatus<H::ExtraStatus>>,
    /// Whether `_mnemo.status_history` key was present (even if empty).
    pub has_status_history: bool,
    /// `_mnemo.status_history` entries.
    pub status_history: StatusHistory<H>,
    /// Task `_mnemo.slug` or finding `_mnemo.finding_id`.
    pub name: Option<H::Name>,
    /// `_mnemo.merge_name`
    pub merge_name: Option<H::Name>,
    /// Task `_mnemo.owner`
    pub owner: Option<H::Agent>,
    /// Finding `_mnemo.category == "SECURITY"`.
    pub is_security_finding: bool,
    /// `_mnemo.visibility` (only rewritten for `SECURITY` findings).
    pub visibility: Option<VisibilityTag>,
    /// Message `_mnemo.delivery`.
    pub delivery: DeliveryRank,
    /// Message `_mnemo.seen_by`.
    pub seen_by: TinySet<H, H::Agent>,
    /// Message `_mnemo.ready_seen_by`.
    pub ready_seen_by: TinySet<H, H::Agent>,
    /// Message `_mnemo.acked_at`.
    pub acked_at: Option<H::Time>,
    /// Whether this record is a well-formed message eligible for
    /// `compact_drops` pruning.
    pub prunable_message: bool,

    // --- Manifest metadata ---
    /// `_mnemo.hlc_since`
    pub hlc_since: Option<H::Stamp>,
}

impl<H: PureHasher> Default for CoreRecord<H> {
    fn default() -> Self {
        Self::minimal(
            H::Id::default(),
            CoreKind::Fact,
            H::Time::default(),
            H::Payload::default(),
        )
    }
}

impl<H: PureHasher> CoreRecord<H> {
    /// Construct a minimal record with all optional metadata cleared.
    pub fn minimal(id: H::Id, kind: CoreKind, created_at: H::Time, payload: H::Payload) -> Self {
        Self {
            id,
            kind,
            created_at,
            accessed_at: created_at,
            access_count: H::Count::default(),
            ttl_secs: None,
            payload,
            hlc: None,
            first_hlc: None,
            updated_at: None,
            ver: None,
            hlc_prev: OrdSet::new(),
            slot: None,
            supersedes: None,
            superseded_by: None,
            invalid_at: None,
            merge_linked: MergeLinked::Absent,
            merge_settled: false,
            merge_conflict: false,
            merge_source: None,
            merge_heads: OrdSet::new(),
            merge_status_conflict: false,
            merge_status_heads: OrdMap::new(),
            tombstone_of: None,
            tombstone_key: None,
            tombstone_thread_turn: None,
            tombstone_supersedes: TombstoneSupersedes::Absent,
            tombstone_after: None,
            turn: None,
            part: H::Part::default(),
            status: None,
            has_status_history: false,
            status_history: H::TinyList::new(),
            name: None,
            merge_name: None,
            owner: None,
            is_security_finding: false,
            visibility: None,
            delivery: DeliveryRank::None,
            seen_by: OrdSet::new(),
            ready_seen_by: OrdSet::new(),
            acked_at: None,
            prunable_message: false,
            hlc_since: None,
        }
    }
}

/// Complete merge/sync state of a brain replica.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreState<H: PureHasher> {
    /// Live records keyed by raw ULID `u128`.
    pub records: BigMap<H, H::Id, CoreRecord<H>>,
    /// Ids of deleted catalog rows lacking a tombstone (older-build deletes).
    pub deleted: BigSet<H, H::Id>,
    /// Whether the brain has a non-zero vector dimension.
    pub has_dims: bool,
}

impl<H: PureHasher> CoreState<H> {
    /// Create an empty state.
    pub fn empty(has_dims: bool) -> Self {
        Self {
            records: OrdMap::new(),
            deleted: OrdSet::new(),
            has_dims,
        }
    }

    /// Create an empty state with preallocated capacity.
    pub fn with_capacity(has_dims: bool, cap: usize) -> Self {
        Self {
            records: OrdMap::with_capacity(cap),
            deleted: OrdSet::new(),
            has_dims,
        }
    }
}

/// Incremental sync envelope containing a closed subset of records and
/// markerless deletes exported from a replica.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Envelope<H: PureHasher> {
    /// Exported records keyed by raw ULID `u128`.
    pub records: BigMap<H, H::Id, CoreRecord<H>>,
    /// Markerless deletes carried when the source had no dimensions to
    /// materialize tombstones directly.
    pub deleted: BigSet<H, H::Id>,
}

impl<H: PureHasher> Envelope<H> {
    /// Create an empty envelope.
    pub fn empty() -> Self {
        Self {
            records: OrdMap::new(),
            deleted: OrdSet::new(),
        }
    }

    /// View this envelope as a [`CoreState`] for transition application.
    pub fn into_state(self, has_dims: bool) -> CoreState<H> {
        CoreState {
            records: self.records,
            deleted: self.deleted,
            has_dims,
        }
    }
}

/// Rule (2): the single comparison timestamp number per record.
pub fn number<H: PureHasher>(r: &CoreRecord<H>, h: &H) -> H::Stamp {
    let updated = r.updated_at.map(|s| h.stamp_from_secs(s));
    match (r.hlc, updated) {
        (None, None) => h.stamp_from_secs(r.created_at),
        (hlc, u) => hlc.unwrap_or_default().max(u.unwrap_or_default()),
    }
}

fn is_expired<H: PureHasher>(r: &CoreRecord<H>, now_ms: H::Stamp, h: &H) -> bool {
    r.ttl_secs
        .is_some_and(|ttl| h.is_expired(r.created_at, ttl, now_ms))
}

fn compact_drops<H: PureHasher>(r: &CoreRecord<H>, now_ms: H::Stamp, h: &H) -> bool {
    r.prunable_message
        && r.kind == CoreKind::Message
        && matches!(r.status, Some(CoreStatus::Acked))
        && r.acked_at.is_some_and(|t| h.is_prunable_acked(t, now_ms))
}

fn same_visible<H: PureHasher>(a: &CoreRecord<H>, b: &CoreRecord<H>, h: &H) -> bool {
    h.content_hash(a) == h.content_hash(b)
}

fn wins<H: PureHasher>(a: &CoreRecord<H>, b: &CoreRecord<H>, h: &H) -> bool {
    number(a, h)
        .cmp(&number(b, h))
        .then_with(|| h.content_hash(a).cmp(&h.content_hash(b)))
        .then_with(|| h.core_cmp(a, b))
        .is_ge()
}

fn changed_later<H: PureHasher>(r: &CoreRecord<H>) -> bool {
    match r.kind {
        CoreKind::Task | CoreKind::Finding => true,
        CoreKind::Fact => r.slot.is_some(),
        _ => false,
    }
}

fn written_over<H: PureHasher>(r: &CoreRecord<H>) -> Option<H::Id> {
    match r.merge_linked {
        MergeLinked::Absent => r.supersedes,
        MergeLinked::UnlinkedNull => None,
        MergeLinked::LinkedTo(u) => Some(u),
    }
}

fn written_core<H: PureHasher>(r: &CoreRecord<H>) -> CoreRecord<H> {
    let mut c = r.clone();
    if matches!(r.kind, CoreKind::Fact | CoreKind::Manifest) && r.slot.is_some() {
        let over = written_over(r);
        c.superseded_by = None;
        c.invalid_at = None;
        c.merge_linked = MergeLinked::Absent;
        c.merge_conflict = false;
        c.merge_heads.clear();
        c.supersedes = over;
    }
    c.accessed_at = H::Time::default();
    c.access_count = H::Count::default();
    c
}

fn version<H: PureHasher>(r: &CoreRecord<H>) -> Option<Pair<H>> {
    Some((r.hlc?, r.ver?))
}

fn own_pair<H: PureHasher>(r: &CoreRecord<H>, h: &H) -> Pair<H> {
    let stamp = r.hlc.unwrap_or_else(|| number(r, h));
    let ver = match r.ver {
        Some(v) => v,
        None => {
            let is_keyed =
                matches!(r.kind, CoreKind::Fact | CoreKind::Manifest) && r.slot.is_some();
            if !is_keyed
                && r.accessed_at == H::Time::default()
                && r.access_count == H::Count::default()
            {
                h.version_hash(r)
            } else {
                h.version_hash(&written_core(r))
            }
        }
    };
    (stamp, ver)
}

fn own_head<H: PureHasher>(r: &CoreRecord<H>, h: &H) -> Head<H> {
    let (s, v) = own_pair(r, h);
    (s, v, h.group_hash(r))
}

fn heads<H: PureHasher>(r: &CoreRecord<H>, h: &H) -> SmallSet<H, Head<H>> {
    if !r.merge_heads.is_empty() {
        return r.merge_heads.clone();
    }
    let own = own_head(r, h);
    if r.kind == CoreKind::Fact && h.ver_is_merged(own.1) {
        let mut held: SmallSet<H, Head<H>> = OrdSet::new();
        let mut i = 0;
        let len = r.hlc_prev.len();
        while i < len {
            let p = *r.hlc_prev.at(i);
            if p.0 == own.0 && !h.ver_is_merged(p.1) {
                held.push_sorted((p.0, p.1, own.2));
            }
            i += 1;
        }
        if !held.is_empty() {
            return held;
        }
    }
    OrdSet::singleton(own)
}

fn pair<S: Copy, V: Copy, G>(h: &(S, V, G)) -> (S, V) {
    (h.0, h.1)
}

fn heads_has_pair<H: PureHasher>(hs: &SmallSet<H, Head<H>>, p: Pair<H>) -> bool {
    let mut i = 0;
    let len = hs.len();
    while i < len {
        if pair(hs.at(i)) == p {
            return true;
        }
        i += 1;
    }
    false
}

fn covers<H: PureHasher>(
    y: &CoreRecord<H>,
    hy: &SmallSet<H, Head<H>>,
    hx: &SmallSet<H, Head<H>>,
) -> bool {
    let mut i = 0;
    let len = hx.len();
    while i < len {
        let p = pair(hx.at(i));
        if !y.hlc_prev.contains(&p) && !heads_has_pair::<H>(hy, p) {
            return false;
        }
        i += 1;
    }
    true
}

fn joined_heads<H: PureHasher>(
    a: &CoreRecord<H>,
    ha: &SmallSet<H, Head<H>>,
    b: &CoreRecord<H>,
    hb: &SmallSet<H, Head<H>>,
) -> SmallSet<H, Head<H>> {
    let edited_from = |r: &CoreRecord<H>, hr: &SmallSet<H, Head<H>>| -> SmallSet<H, Pair<H>> {
        let mut out: SmallSet<H, Pair<H>> = OrdSet::new();
        let mut i = 0;
        let len = r.hlc_prev.len();
        while i < len {
            let p = *r.hlc_prev.at(i);
            if !heads_has_pair::<H>(hr, p) {
                out.push_sorted(p);
            }
            i += 1;
        }
        out
    };
    let ea = edited_from(a, ha);
    let eb = edited_from(b, hb);
    let mut joined: SmallSet<H, Head<H>> = OrdSet::new();
    let mut ia = 0;
    while ia < ha.len() {
        let h = *ha.at(ia);
        if !eb.contains(&pair(&h)) {
            joined.push_sorted(h);
        }
        ia += 1;
    }
    let mut ib = 0;
    while ib < hb.len() {
        let h = *hb.at(ib);
        if !ea.contains(&pair(&h)) {
            joined.insert(h);
        }
        ib += 1;
    }
    joined
}

fn flag_follows_heads<H: PureHasher>(r: &CoreRecord<H>) -> bool {
    matches!(
        r.kind,
        CoreKind::Essence | CoreKind::Task | CoreKind::Finding
    )
}

fn set_flag<H: PureHasher>(body: &mut CoreRecord<H>, hs: &SmallSet<H, Head<H>>) -> bool {
    let mut texts: SmallSet<H, H::GroupHash> = OrdSet::new();
    let mut i = 0;
    let len = hs.len();
    while i < len {
        texts.insert(hs.at(i).2);
        i += 1;
    }
    let on = texts.len() >= 2 || body.merge_name.is_some() || body.merge_status_conflict;
    body.merge_conflict = on;
    on
}

/// Retain the [`HLC_PREV_KEEP`] largest `(stamp, ver)` pairs in `r.hlc_prev`.
pub fn set_hlc_prev<H: PureHasher>(r: &mut CoreRecord<H>, before: SmallSet<H, Pair<H>>) {
    let len = before.len();
    if len <= HLC_PREV_KEEP {
        r.hlc_prev = before;
        return;
    }
    let mut out: SmallSet<H, Pair<H>> = OrdSet::new();
    let start = len - HLC_PREV_KEEP;
    let mut i = start;
    while i < len {
        out.push_sorted(*before.at(i));
        i += 1;
    }
    r.hlc_prev = out;
}

fn name_version<H: PureHasher>(
    a: &CoreRecord<H>,
    b: &CoreRecord<H>,
    body: &mut CoreRecord<H>,
    h: &H,
) {
    if body.hlc.is_none() {
        return;
    }
    let same = if h.same_core(a, body) {
        Some(a)
    } else if h.same_core(b, body) {
        Some(b)
    } else {
        None
    };
    body.ver = match same {
        Some(m) => m.ver,
        None => Some(h.ver_mark_merged(h.version_hash(body))),
    };
}

fn merged_prev<H: PureHasher>(
    a: &CoreRecord<H>,
    b: &CoreRecord<H>,
    body: &mut CoreRecord<H>,
    h: &H,
) {
    let own = version(body);
    let mut all: BigSet<H, Pair<H>> = OrdSet::new();
    let mut ia = 0;
    while ia < a.hlc_prev.len() {
        let p = *a.hlc_prev.at(ia);
        if Some(p) != own {
            all.push_sorted(p);
        }
        ia += 1;
    }
    let mut ib = 0;
    while ib < b.hlc_prev.len() {
        let p = *b.hlc_prev.at(ib);
        if Some(p) != own {
            all.insert(p);
        }
        ib += 1;
    }
    for m in [a, b] {
        if let Some((s, v)) = version(m) {
            if !h.ver_is_merged(v) && Some((s, v)) != own {
                all.insert((s, v));
            }
        }
    }
    let mut trimmed: SmallSet<H, Pair<H>> = OrdSet::new();
    let len = all.len();
    if len <= HLC_PREV_KEEP {
        let mut i = 0;
        while i < len {
            trimmed.push_sorted(*all.at(i));
            i += 1;
        }
    } else {
        let mut i = len - HLC_PREV_KEEP;
        while i < len {
            trimmed.push_sorted(*all.at(i));
            i += 1;
        }
    }
    body.hlc_prev = trimmed;
    if let Some((st, ov)) = version(body) {
        if h.ver_is_merged(ov) {
            let vh = h.ver_clear_merged(ov);
            let real = body.hlc_prev.contains(&(st, vh))
                || version(a) == Some((st, vh))
                || version(b) == Some((st, vh));
            if real {
                body.hlc_prev.remove(&(st, vh));
                body.ver = Some(vh);
            }
        }
    }
}

fn keep_flag<H: PureHasher>(a: &CoreRecord<H>, b: &CoreRecord<H>, body: &mut CoreRecord<H>) {
    if a.merge_conflict || b.merge_conflict {
        body.merge_conflict = true;
    }
}

/// Whether `r` is a pristine conflict copy created by a merge (never edited
/// since).
pub fn pristine_copy<H: PureHasher>(r: &CoreRecord<H>, h: &H) -> bool {
    r.kind == CoreKind::Fact
        && !r.merge_heads.is_empty()
        && r.merge_source
            .is_some_and(|s| r.id == h.copy_id(s, &h.content_hash(r)))
}

fn build_copy<H: PureHasher>(
    source: H::Id,
    cand: &CoreRecord<H>,
    list: &SmallSet<H, Head<H>>,
    src: Option<&CoreRecord<H>>,
    h: &H,
) -> CoreRecord<H> {
    let id = h.copy_id(source, &h.content_hash(cand));
    let mut c = CoreRecord::minimal(
        id,
        CoreKind::Fact,
        cand.created_at,
        h.copy_payload(&cand.payload),
    );
    c.ttl_secs = cand.ttl_secs;
    let mut top: Option<Head<H>> = None;
    let mut i = 0;
    let len = list.len();
    while i < len {
        let head = *list.at(i);
        if top.is_none_or(|cur| pair(&head) > pair(&cur)) {
            top = Some(head);
        }
        i += 1;
    }
    let top = top.expect("one version");
    c.hlc = Some(top.0);
    c.ver = Some(top.1);
    c.updated_at = Some(h.secs_from_stamp(top.0));
    c.merge_conflict = true;
    c.merge_source = Some(source);
    c.merge_heads = list.clone();
    if let Some(s) = src {
        c.superseded_by = s.superseded_by;
        c.invalid_at = s.invalid_at;
    }
    c.accessed_at = c.created_at;
    c.access_count = H::Count::default();
    c
}

fn list_contains<T: PartialEq, L: PureList<T>>(xs: &L, target: &T) -> bool {
    let mut i = 0;
    let len = xs.len();
    while i < len {
        if xs.at(i) == target {
            return true;
        }
        i += 1;
    }
    false
}

fn union_history<H: PureHasher>(a: &CoreRecord<H>, b: &CoreRecord<H>) -> StatusHistory<H> {
    type EntryMap<H> = SmallMap<
        H,
        (<H as PureHasher>::Time, <H as PureHasher>::HistoryTag),
        HistoryEntry<
            <H as PureHasher>::Time,
            <H as PureHasher>::Agent,
            <H as PureHasher>::HistoryTag,
        >,
    >;
    let mut seen: EntryMap<H> = OrdMap::new();
    for src in [&a.status_history, &b.status_history] {
        let mut i = 0;
        while i < src.len() {
            let e = src.at(i);
            let k = (e.at, e.tag.clone());
            if !seen.contains_key(&k) {
                seen.insert(k, e.clone());
            }
            i += 1;
        }
    }
    let mut out = H::TinyList::with_capacity(seen.len());
    let mut i = 0;
    while i < seen.len() {
        out.push(seen.at(i).1.clone());
        i += 1;
    }
    out
}

fn put_history<H: PureHasher>(
    body: &mut CoreRecord<H>,
    a: &CoreRecord<H>,
    b: &CoreRecord<H>,
    history: StatusHistory<H>,
) {
    let had = a.has_status_history || b.has_status_history;
    if had || !history.is_empty() {
        body.has_status_history = true;
        body.status_history = history;
    } else {
        body.has_status_history = false;
        body.status_history.clear();
    }
}

fn own_status_changes<H: PureHasher>(m: &CoreRecord<H>) -> TinySet<H, StatusChangeKey<H>> {
    let mut out: TinySet<H, StatusChangeKey<H>> = OrdSet::new();
    let mut i = 0;
    while i < m.status_history.len() {
        let e = m.status_history.at(i);
        if e.changes_status {
            out.insert((e.at, e.tag.clone()));
        }
        i += 1;
    }
    out
}

fn is_strict_subset<H: PureHasher>(
    a: &TinySet<H, StatusChangeKey<H>>,
    b: &TinySet<H, StatusChangeKey<H>>,
) -> bool {
    if a.len() >= b.len() {
        return false;
    }
    for x in a.iter() {
        if !b.contains(x) {
            return false;
        }
    }
    true
}

fn status_heads_outcome<H: PureHasher>(
    sh: &StatusHeads<H>,
) -> (Option<CoreStatus<H::ExtraStatus>>, bool) {
    let n = sh.len();
    if n == 0 {
        return (None, false);
    }
    let mut first_st: Option<&CoreStatus<H::ExtraStatus>> = None;
    let mut conflict = false;
    type BestStatus<'a, H> = (
        &'a StatusChangeKey<H>,
        Pair<H>,
        &'a CoreStatus<<H as PureHasher>::ExtraStatus>,
    );
    let mut best: Option<BestStatus<'_, H>> = None;
    let mut i = 0;
    while i < n {
        let (p_i, (st_i, ch_i)) = sh.at(i);
        if !ch_i.is_empty() {
            let mut dominated = false;
            let mut j = 0;
            while j < n {
                if j != i {
                    let (_, (_, ch_j)) = sh.at(j);
                    if is_strict_subset::<H>(ch_i, ch_j) {
                        dominated = true;
                        break;
                    }
                }
                j += 1;
            }
            if !dominated {
                match first_st {
                    None => first_st = Some(st_i),
                    Some(prev) if prev != st_i => conflict = true,
                    Some(_) => {}
                }
                let max_ch = ch_i.get_index(ch_i.len() - 1).expect("non-empty");
                let better = match best {
                    None => true,
                    Some((b_ch, b_p, _)) => (max_ch, *p_i) > (b_ch, b_p),
                };
                if better {
                    best = Some((max_ch, *p_i, st_i));
                }
            }
        }
        i += 1;
    }
    (best.map(|(_, _, st)| st.clone()), conflict)
}

struct Resolved<H: PureHasher> {
    body: CoreRecord<H>,
    copy: Option<CoreRecord<H>>,
}

fn resolve<H: PureHasher>(a: &CoreRecord<H>, b: &CoreRecord<H>, h: &H) -> Resolved<H> {
    let (ha, hb) = (heads(a, h), heads(b, h));
    let (a_covers, b_covers) = (covers(a, &ha, &hb), covers(b, &hb, &ha));
    let hs = joined_heads(a, &ha, b, &hb);
    let mut copy = None;
    let mut body = if a_covers != b_covers {
        let (mut body, d, hd) = if b_covers {
            (b.clone(), b, &hb)
        } else {
            (a.clone(), a, &ha)
        };
        body.accessed_at = a.accessed_at.max(b.accessed_at);
        body.access_count = a.access_count.max(b.access_count);
        if hs != *hd && !hs.is_empty() {
            if hs.len() >= 2 {
                body.merge_heads = hs.clone();
            } else {
                body.merge_heads.clear();
            }
            if matches!(d.kind, CoreKind::Task | CoreKind::Finding)
                && !body.merge_status_heads.is_empty()
            {
                let mut pruned: StatusHeads<H> = OrdMap::new();
                if hs.len() >= 2 {
                    let mut i = 0;
                    while i < body.merge_status_heads.len() {
                        let (p, val) = body.merge_status_heads.at(i);
                        if heads_has_pair::<H>(&hs, *p) && !val.1.is_empty() {
                            pruned.insert(*p, val.clone());
                        }
                        i += 1;
                    }
                }
                let (_, conflict) = status_heads_outcome::<H>(&pruned);
                body.merge_status_conflict = conflict;
                body.merge_status_heads = pruned;
            }
        }
        if flag_follows_heads(d) {
            set_flag(&mut body, &hs);
        }
        body
    } else {
        let a_wins = wins(a, b, h);
        let (w, l, mut body) = if a_wins {
            (a, b, a.clone())
        } else {
            (b, a, b.clone())
        };
        body.accessed_at = a.accessed_at.max(b.accessed_at);
        body.access_count = a.access_count.max(b.access_count);

        let max_hlc = match (a.hlc, b.hlc) {
            (Some(x), Some(y)) => Some(x.max(y)),
            (Some(x), None) | (None, Some(x)) => Some(x),
            (None, None) => None,
        };
        if let Some(hlc) = max_hlc {
            body.hlc = Some(hlc);
        }
        let max_u = match (a.updated_at, b.updated_at) {
            (Some(x), Some(y)) => Some(x.max(y)),
            (Some(x), None) | (None, Some(x)) => Some(x),
            (None, None) => None,
        };
        if let Some(u) = max_u {
            body.updated_at = Some(u);
        }

        match w.kind {
            CoreKind::Fact => {
                if w.slot.is_none() {
                    let mark = |m: &CoreRecord<H>| m.superseded_by.map(|by| (by, m.invalid_at));
                    if let Some((by, at)) = mark(w).or_else(|| mark(l)) {
                        body.superseded_by = Some(by);
                        body.invalid_at = at;
                    }
                }
                if !same_visible(a, b, h) {
                    let mut c = l.clone();
                    c.id = h.copy_id(l.id, &h.content_hash(l));
                    c.slot = None;
                    c.supersedes = None;
                    c.hlc_prev.clear();
                    c.superseded_by = body.superseded_by;
                    c.invalid_at = body.invalid_at;
                    c.merge_conflict = true;
                    c.merge_source = Some(l.id);
                    copy = Some(c);
                }
            }
            CoreKind::Essence => {
                let status = if matches!(a.status, Some(CoreStatus::Resolved))
                    || matches!(b.status, Some(CoreStatus::Resolved))
                {
                    Some(CoreStatus::Resolved)
                } else {
                    w.status.clone()
                };
                body.status = status;
                put_history(&mut body, a, b, union_history(a, b));
            }
            CoreKind::Task | CoreKind::Finding => {
                let finding = w.kind == CoreKind::Finding;
                let is_fin = |s: &Option<CoreStatus<H::ExtraStatus>>| {
                    if finding {
                        matches!(s, Some(CoreStatus::Verified))
                    } else {
                        matches!(s, Some(CoreStatus::Done))
                    }
                };
                let history = union_history(a, b);
                let mut merged_sh: StatusHeads<H> = OrdMap::new();
                let mut collect_side = |m: &CoreRecord<H>, hm: &SmallSet<H, Head<H>>| {
                    if !m.merge_status_heads.is_empty() {
                        let mut i = 0;
                        while i < m.merge_status_heads.len() {
                            let (p, val) = m.merge_status_heads.at(i);
                            if heads_has_pair::<H>(&hs, *p) && !val.1.is_empty() {
                                merged_sh.insert(*p, val.clone());
                            }
                            i += 1;
                        }
                    } else {
                        let ch = own_status_changes(m);
                        if !ch.is_empty() {
                            if let Some(s) = &m.status {
                                let mut hi = 0;
                                while hi < hm.len() {
                                    let p = pair(hm.at(hi));
                                    if heads_has_pair::<H>(&hs, p) {
                                        merged_sh.insert(p, (s.clone(), ch.clone()));
                                    }
                                    hi += 1;
                                }
                            }
                        }
                    }
                };
                collect_side(a, &ha);
                collect_side(b, &hb);
                if hs.len() < 2 {
                    merged_sh = OrdMap::new();
                }
                let (sh_winner, sh_conflict) = status_heads_outcome::<H>(&merged_sh);
                let status = if is_fin(&a.status) || is_fin(&b.status) {
                    Some(if finding {
                        CoreStatus::Verified
                    } else {
                        CoreStatus::Done
                    })
                } else {
                    sh_winner.or_else(|| w.status.clone())
                };
                let legacy_conflict = (a.merge_status_conflict && a.merge_status_heads.is_empty())
                    || (b.merge_status_conflict && b.merge_status_heads.is_empty());
                body.merge_status_conflict =
                    sh_conflict || (merged_sh.is_empty() && legacy_conflict);
                body.merge_status_heads = merged_sh;
                if !finding {
                    body.owner = if matches!(status, Some(CoreStatus::Queued)) {
                        None
                    } else {
                        let mut last_active: Option<H::Agent> = None;
                        let mut idx = history.len();
                        while idx > 0 {
                            idx -= 1;
                            if let Some(by) = &history.at(idx).to_active_by {
                                last_active = Some(by.clone());
                                break;
                            }
                        }
                        last_active.or_else(|| w.owner.clone())
                    };
                }
                if finding && w.is_security_finding {
                    body.visibility = Some(if matches!(status, Some(CoreStatus::Verified)) {
                        VisibilityTag::Team
                    } else {
                        VisibilityTag::Private
                    });
                }
                body.status = status;
                put_history(&mut body, a, b, history);
            }
            CoreKind::Message => {
                body.delivery = a.delivery.max(b.delivery);
                let mut seen_by = a.seen_by.clone();
                let mut si = 0;
                while si < b.seen_by.len() {
                    seen_by.insert(b.seen_by.at(si).clone());
                    si += 1;
                }
                body.seen_by = seen_by;
                let mut ready_seen_by = a.ready_seen_by.clone();
                let mut ri = 0;
                while ri < b.ready_seen_by.len() {
                    ready_seen_by.insert(b.ready_seen_by.at(ri).clone());
                    ri += 1;
                }
                body.ready_seen_by = ready_seen_by;
                let acked_a = if matches!(a.status, Some(CoreStatus::Acked)) {
                    a.acked_at
                } else {
                    None
                };
                let acked_b = if matches!(b.status, Some(CoreStatus::Acked)) {
                    b.acked_at
                } else {
                    None
                };
                let acked_at = match (acked_a, acked_b) {
                    (Some(x), Some(y)) => Some(x.min(y)),
                    (x, None) | (None, x) => x,
                };
                if matches!(a.status, Some(CoreStatus::Acked))
                    || matches!(b.status, Some(CoreStatus::Acked))
                {
                    body.status = Some(CoreStatus::Acked);
                    body.acked_at = acked_at;
                }
                put_history(&mut body, a, b, union_history(a, b));
            }
            CoreKind::Manifest => {
                body.hlc_since = a.hlc_since.zip(b.hlc_since).map(|(x, y)| x.max(y));
            }
            CoreKind::Turn | CoreKind::Local | CoreKind::Tombstone | CoreKind::Engine => {}
        }

        if flag_follows_heads(w) {
            set_flag(&mut body, &hs);
        } else {
            keep_flag(a, b, &mut body);
        }
        if hs.len() >= 2 {
            body.merge_heads = hs;
        } else {
            body.merge_heads.clear();
        }
        body
    };

    name_version(a, b, &mut body, h);
    merged_prev(a, b, &mut body, h);
    Resolved { body, copy }
}

struct Side<'a, H: PureHasher> {
    records: &'a BigMap<H, H::Id, CoreRecord<H>>,
    held_mask: H::BigList<bool>,
    marks: H::BigList<(H::Id, H::Id)>,
}

impl<H: PureHasher> Side<'_, H> {
    fn held_get(&self, id: H::Id) -> Option<&CoreRecord<H>> {
        let mut i = 0;
        let len = self.records.len();
        while i < len {
            let &(rid, ref rec) = self.records.at(i);
            if rid == id {
                return if *self.held_mask.at(i) {
                    Some(rec)
                } else {
                    None
                };
            }
            i += 1;
        }
        None
    }
}

fn written_order_indexed<H: PureHasher, K: Default + Clone + Ord + Debug>(
    before_idx: &H::BigList<Option<usize>>,
    keys: &H::BigList<K>,
) -> H::BigList<usize> {
    let n = keys.len();
    let mut placed: H::BigList<bool> = H::BigList::with_capacity(n);
    let mut i = 0;
    while i < n {
        placed.push(false);
        i += 1;
    }
    let mut order: H::BigList<usize> = H::BigList::with_capacity(n);
    let mut step = 0;
    while step < n {
        let mut best_ready: Option<usize> = None;
        let mut best_any: Option<usize> = None;
        let mut j = 0;
        while j < n {
            if !*placed.at(j) {
                let kj = keys.at(j);
                if best_any.is_none_or(|b| kj < keys.at(b)) {
                    best_any = Some(j);
                }
                let ready = match *before_idx.at(j) {
                    None => true,
                    Some(p) => *placed.at(p),
                };
                if ready && best_ready.is_none_or(|b| kj < keys.at(b)) {
                    best_ready = Some(j);
                }
            }
            j += 1;
        }
        let pick = best_ready.or(best_any).expect("an unplaced version");
        *placed.at_mut(pick) = true;
        order.push(pick);
        step += 1;
    }
    order
}

fn relink_slots<H: PureHasher>(
    out: &mut BigMap<H, H::Id, CoreRecord<H>>,
    sides: &[Side<'_, H>; 2],
    any_tombstone: bool,
    h: &H,
) {
    let out_len = out.len();
    let mut out_ids: H::BigList<H::Id> = H::BigList::with_capacity(out_len);
    let mut idx = 0;
    while idx < out_len {
        out_ids.push(out.at(idx).0);
        idx += 1;
    }
    let out_has = |id: H::Id| list_contains(&out_ids, &id);

    // Collect distinct slots into a flat 1D list (no 2D OrdMap<Slot, List>).
    let mut distinct_slots: H::BigList<H::Slot> = H::BigList::new();
    let mut idx = 0;
    while idx < out_len {
        let m = &out.at(idx).1;
        if matches!(m.kind, CoreKind::Fact | CoreKind::Manifest) && m.merge_source.is_none() {
            if let Some(slot) = &m.slot {
                if !list_contains(&distinct_slots, slot) {
                    distinct_slots.push(slot.clone());
                }
            }
        }
        idx += 1;
    }
    if distinct_slots.is_empty() {
        return;
    }

    // Collect deleted keyed-version links into flat lists (no nested maps).
    let mut gone_over_ids: H::BigList<H::Id> = H::BigList::new();
    let mut gone_over_vals: H::BigList<Option<H::Id>> = H::BigList::new();
    let mut merged_after_ids: H::BigList<H::Id> = H::BigList::new();
    let mut merged_after_prev: H::BigList<H::Id> = H::BigList::new();
    if any_tombstone {
        let mut idx = 0;
        while idx < out_len {
            let m = &out.at(idx).1;
            if m.kind == CoreKind::Tombstone {
                if let Some(t) = m.tombstone_of {
                    if !out_has(t) {
                        let over = match m.tombstone_supersedes {
                            TombstoneSupersedes::Absent => None,
                            TombstoneSupersedes::NoneNull => Some(None),
                            TombstoneSupersedes::Target(u) => Some(Some(u)),
                        };
                        if let Some(ov) = over {
                            let mut found = false;
                            let mut gi = 0;
                            while gi < gone_over_ids.len() {
                                if *gone_over_ids.at(gi) == t {
                                    *gone_over_vals.at_mut(gi) = ov;
                                    found = true;
                                    break;
                                }
                                gi += 1;
                            }
                            if !found {
                                gone_over_ids.push(t);
                                gone_over_vals.push(ov);
                            }
                        }
                        if let Some(p) = m.tombstone_after {
                            let mut found = false;
                            let mut mi = 0;
                            while mi < merged_after_ids.len() {
                                if *merged_after_ids.at(mi) == t {
                                    *merged_after_prev.at_mut(mi) = p;
                                    found = true;
                                    break;
                                }
                                mi += 1;
                            }
                            if !found {
                                merged_after_ids.push(t);
                                merged_after_prev.push(p);
                            }
                        }
                    }
                }
            }
            idx += 1;
        }
    }

    // Fallback `linked_from` from input `_mnemo.superseded_by` marks for
    // deleted targets lacking `_mnemo.tombstone_supersedes`.
    let mut linked_targets: H::BigList<H::Id> = H::BigList::new();
    let mut linked_parents: H::BigList<H::Id> = H::BigList::new();
    for side in sides {
        let mut j = 0;
        while j < side.marks.len() {
            let (id, t) = *side.marks.at(j);
            if !out_has(t) {
                let mut found = false;
                let mut li = 0;
                while li < linked_targets.len() {
                    if *linked_targets.at(li) == t {
                        let cur = linked_parents.at_mut(li);
                        if id < *cur {
                            *cur = id;
                        }
                        found = true;
                        break;
                    }
                    li += 1;
                }
                if !found {
                    linked_targets.push(t);
                    linked_parents.push(id);
                }
            }
            j += 1;
        }
    }
    let mut li = 0;
    while li < linked_targets.len() {
        let t = *linked_targets.at(li);
        let p = *linked_parents.at(li);
        if !list_contains(&gone_over_ids, &t) {
            gone_over_ids.push(t);
            gone_over_vals.push(Some(p));
        }
        li += 1;
    }

    let has_gone = !gone_over_ids.is_empty() || !merged_after_ids.is_empty();

    let merged_after_of = |target: H::Id| -> Option<H::Id> {
        let mut mi = 0;
        while mi < merged_after_ids.len() {
            if *merged_after_ids.at(mi) == target {
                return Some(*merged_after_prev.at(mi));
            }
            mi += 1;
        }
        None
    };

    // Collect every deleted node referenced by `gone_over` or `merged_after`
    // into one flat indexed table `gone_nodes[0..gn_len]` so all graph walks
    // operate on tiny `usize` indices rather than `u128` ITE trees.
    let mut gone_nodes: H::BigList<H::Id> = H::BigList::new();
    let mut gn_over: H::BigList<Option<H::Id>> = H::BigList::new();
    let mut gn_after: H::BigList<Option<H::Id>> = H::BigList::new();
    if has_gone {
        let mut gi = 0;
        while gi < gone_over_ids.len() {
            let t = *gone_over_ids.at(gi);
            gone_nodes.push(t);
            gn_over.push(*gone_over_vals.at(gi));
            gn_after.push(merged_after_of(t));
            gi += 1;
        }
        let mut mi = 0;
        while mi < merged_after_ids.len() {
            let t = *merged_after_ids.at(mi);
            if !list_contains(&gone_nodes, &t) {
                gone_nodes.push(t);
                gn_over.push(None);
                gn_after.push(Some(*merged_after_prev.at(mi)));
            }
            mi += 1;
        }
    }
    let gn_len = gone_nodes.len();
    let gone_idx_of = |id: H::Id| -> Option<usize> {
        let mut k = 0;
        while k < gn_len {
            if *gone_nodes.at(k) == id {
                return Some(k);
            }
            k += 1;
        }
        None
    };

    let mut s_idx = 0;
    while s_idx < distinct_slots.len() {
        let target_slot = distinct_slots.at(s_idx);
        s_idx += 1;
        let mut member_out_idxs: H::BigList<usize> = H::BigList::new();
        let mut oi = 0;
        while oi < out_len {
            let m = &out.at(oi).1;
            if matches!(m.kind, CoreKind::Fact | CoreKind::Manifest)
                && m.merge_source.is_none()
                && m.slot.as_ref() == Some(target_slot)
            {
                member_out_idxs.push(oi);
            }
            oi += 1;
        }
        let mlen = member_out_idxs.len();

        // Pre-extract slot fields once into tiny flat arrays so inner loops
        // never touch `out` or `CoreRecord`.
        let mut m_ids: H::BigList<H::Id> = H::BigList::with_capacity(mlen);
        let mut m_written: H::BigList<Option<H::Id>> = H::BigList::with_capacity(mlen);
        type SlotKey<H> = (
            <H as PureHasher>::Stamp,
            <H as PureHasher>::Time,
            <H as PureHasher>::Id,
        );
        let mut m_keys: H::BigList<SlotKey<H>> = H::BigList::with_capacity(mlen);
        let mut m_created: H::BigList<H::Time> = H::BigList::with_capacity(mlen);
        let mut m_settled: H::BigList<bool> = H::BigList::with_capacity(mlen);
        let mut m_hashes: H::BigList<H::Digest> = H::BigList::with_capacity(mlen);
        let mut m_had_flag: H::BigList<bool> = H::BigList::with_capacity(mlen);
        let mut mi = 0;
        while mi < mlen {
            let oidx = *member_out_idxs.at(mi);
            let &(id, ref m) = out.at(oidx);
            m_ids.push(id);
            let w = written_over(m);
            m_written.push(w);
            let first = m.first_hlc.unwrap_or(h.id_timestamp_ms(id));
            m_keys.push((first, m.created_at, id));
            m_created.push(m.created_at);
            m_settled.push(m.merge_settled);
            m_hashes.push(h.content_hash(m));
            let had = m.merge_conflict
                || sides[0].held_get(id).is_some_and(|v| v.merge_conflict)
                || sides[1].held_get(id).is_some_and(|v| v.merge_conflict);
            m_had_flag.push(had);
            mi += 1;
        }

        let member_idx_of = |id: H::Id| -> Option<usize> {
            let mut k = 0;
            while k < mlen {
                if *m_ids.at(k) == id {
                    return Some(k);
                }
                k += 1;
            }
            None
        };

        // Filter each member's `written` link to same-slot or deleted targets.
        let mut m_over: H::BigList<Option<H::Id>> = H::BigList::with_capacity(mlen);
        let mut m_over_live: H::BigList<Option<usize>> = H::BigList::with_capacity(mlen);
        let mut m_over_gone: H::BigList<Option<usize>> = H::BigList::with_capacity(mlen);
        let mut mi = 0;
        while mi < mlen {
            let raw = *m_written.at(mi);
            let live_k = raw.and_then(member_idx_of);
            let valid = raw.filter(|t| live_k.is_some() || !out_has(*t));
            let gone_k = if has_gone && live_k.is_none() {
                valid.and_then(gone_idx_of)
            } else {
                None
            };
            m_over.push(valid);
            m_over_live.push(live_k);
            m_over_gone.push(gone_k);
            mi += 1;
        }

        // Precompute `gone_nodes` parent indices (`live` or `gone`) once.
        let mut gn_over_live: H::BigList<Option<usize>> = H::BigList::with_capacity(gn_len);
        let mut gn_over_gone: H::BigList<Option<usize>> = H::BigList::with_capacity(gn_len);
        let mut gn_after_live: H::BigList<Option<usize>> = H::BigList::with_capacity(gn_len);
        let mut gn_after_gone: H::BigList<Option<usize>> = H::BigList::with_capacity(gn_len);
        if has_gone {
            let mut gi = 0;
            while gi < gn_len {
                let ov = *gn_over.at(gi);
                let ol = ov.and_then(member_idx_of);
                let og = if ol.is_none() {
                    ov.and_then(gone_idx_of)
                } else {
                    None
                };
                gn_over_live.push(ol);
                gn_over_gone.push(og);

                let af = *gn_after.at(gi);
                let al = af.and_then(member_idx_of);
                let ag = if al.is_none() {
                    af.and_then(gone_idx_of)
                } else {
                    None
                };
                gn_after_live.push(al);
                gn_after_gone.push(ag);
                gi += 1;
            }
        }

        // Single index-only walk per member computing BOTH `before_idx[mi]`
        // and `gone_path` (`m_gone_first[mi] = Some((live_parent, first_gone_id))`).
        let mut before_idx: H::BigList<Option<usize>> = H::BigList::with_capacity(mlen);
        let mut m_gone_first: H::BigList<Option<(usize, H::Id)>> = H::BigList::with_capacity(mlen);
        let mut mi = 0;
        while mi < mlen {
            let mut resolved: Option<usize> = None;
            let mut first_gone: Option<(usize, H::Id)> = None;
            if let Some(k) = *m_over_live.at(mi) {
                if k != mi {
                    resolved = Some(k);
                }
            } else if has_gone {
                if let Some(mut g) = *m_over_gone.at(mi) {
                    let mut steps = 0;
                    while steps <= gn_len {
                        if let Some(k) = *gn_over_live.at(g) {
                            if k != mi {
                                resolved = Some(k);
                            }
                            first_gone = Some((k, *gone_nodes.at(g)));
                            break;
                        }
                        match *gn_over_gone.at(g) {
                            Some(pg) => g = pg,
                            None => break,
                        }
                        steps += 1;
                    }
                }
            }
            before_idx.push(resolved);
            m_gone_first.push(first_gone);
            mi += 1;
        }

        // Precompute `m_has_gone_after[mi]` and `m_ended[mi]` via backwards
        // boolean reachability on `gn_len` indices (replaces `continues` BFS).
        let mut m_has_gone_after: H::BigList<bool> = H::BigList::with_capacity(mlen);
        let mut m_ended: H::BigList<Option<H::Id>> = H::BigList::with_capacity(mlen);
        if !has_gone {
            let mut mi = 0;
            while mi < mlen {
                m_has_gone_after.push(false);
                m_ended.push(None);
                mi += 1;
            }
        } else {
            // `gn_reaches_live[g]` = some live member `m` descends from `g`.
            let mut gn_reaches_live: H::BigList<bool> = H::BigList::with_capacity(gn_len);
            let mut gi = 0;
            while gi < gn_len {
                let mut direct = false;
                let mut k = 0;
                while k < mlen {
                    if *m_over_gone.at(k) == Some(gi) {
                        direct = true;
                        break;
                    }
                    k += 1;
                }
                gn_reaches_live.push(direct);
                gi += 1;
            }
            let mut pass = 0;
            while pass < gn_len {
                let mut gi = 0;
                while gi < gn_len {
                    if *gn_reaches_live.at(gi) {
                        if let Some(pg) = *gn_over_gone.at(gi) {
                            *gn_reaches_live.at_mut(pg) = true;
                        }
                        if let Some(pg) = *gn_after_gone.at(gi) {
                            *gn_reaches_live.at_mut(pg) = true;
                        }
                    }
                    gi += 1;
                }
                pass += 1;
            }
            let mut mi = 0;
            while mi < mlen {
                let mut min_gone: Option<H::Id> = None;
                let mut cont = false;
                // Direct live child of `mi`?
                let mut k = 0;
                while k < mlen {
                    if k != mi && *m_over_live.at(k) == Some(mi) {
                        cont = true;
                        break;
                    }
                    k += 1;
                }
                // Gone children of `mi`?
                let mut gi = 0;
                while gi < gn_len {
                    let is_child =
                        *gn_over_live.at(gi) == Some(mi) || *gn_after_live.at(gi) == Some(mi);
                    if is_child {
                        let gid = *gone_nodes.at(gi);
                        if min_gone.is_none_or(|b| gid < b) {
                            min_gone = Some(gid);
                        }
                        if *gn_reaches_live.at(gi) {
                            cont = true;
                        }
                    }
                    gi += 1;
                }
                m_has_gone_after.push(min_gone.is_some());
                m_ended.push(if cont { None } else { min_gone });
                mi += 1;
            }
        }

        let order = written_order_indexed::<H, _>(&before_idx, &m_keys);

        let mut link_prev: H::BigList<Option<H::Id>> = H::BigList::with_capacity(mlen);
        let mut link_next: H::BigList<Option<H::Id>> = H::BigList::with_capacity(mlen);
        let mut k = 0;
        while k < mlen {
            link_prev.push(None);
            link_next.push(None);
            k += 1;
        }

        let mut pos = 0;
        while pos < order.len() {
            let n_i = *order.at(pos);
            let w = *m_over.at(n_i);
            let w_is_live = m_over_live.at(n_i).is_some();
            let w_gone = if w_is_live { None } else { w };
            if pos == 0 {
                *link_prev.at_mut(n_i) = w_gone;
            } else {
                let p_i = *order.at(pos - 1);
                let p_id = *m_ids.at(p_i);
                let n_id = *m_ids.at(n_i);
                if *m_over_live.at(n_i) == Some(p_i) {
                    *link_prev.at_mut(n_i) = Some(p_id);
                    *link_next.at_mut(p_i) = Some(n_id);
                } else if let Some((gp_i, x)) = *m_gone_first.at(n_i) {
                    if gp_i == p_i {
                        *link_prev.at_mut(n_i) = w_gone;
                        *link_next.at_mut(p_i) = Some(x);
                    } else if let Some(t) = *m_ended.at(p_i) {
                        *link_prev.at_mut(n_i) = w_gone;
                        *link_next.at_mut(p_i) = Some(t);
                    } else {
                        *link_prev.at_mut(n_i) = Some(p_id);
                        *link_next.at_mut(p_i) = Some(n_id);
                    }
                } else if let Some(t) = *m_ended.at(p_i) {
                    *link_prev.at_mut(n_i) = w_gone;
                    *link_next.at_mut(p_i) = Some(t);
                } else {
                    *link_prev.at_mut(n_i) = Some(p_id);
                    *link_next.at_mut(p_i) = Some(n_id);
                }
            }
            pos += 1;
        }
        if !order.is_empty() {
            let last_i = *order.get(order.len() - 1).expect("in bounds");
            *link_next.at_mut(last_i) = *m_ended.at(last_i);
        }

        // Precompute `written_after[i]` for every member `i`.
        let mut m_written_after: H::BigList<bool> = H::BigList::with_capacity(mlen);
        let mut mi = 0;
        while mi < mlen {
            let mut wa = *m_settled.at(mi) || *m_has_gone_after.at(mi);
            if !wa {
                let mut k = 0;
                while k < mlen {
                    if *m_over_live.at(k) == Some(mi) {
                        wa = true;
                        break;
                    }
                    k += 1;
                }
            }
            m_written_after.push(wa);
            mi += 1;
        }

        // Compute `slot_heads` (indices in `0..mlen`).
        let mut slot_heads: H::BigList<usize> = H::BigList::with_capacity(mlen);
        let mut pos = 0;
        while pos < order.len() {
            let n_i = *order.at(pos);
            if !*m_written_after.at(n_i) {
                let mut dup_of_followed = false;
                let h_n = m_hashes.at(n_i);
                let mut k = 0;
                while k < mlen {
                    if k != n_i && *m_written_after.at(k) && m_hashes.at(k) == h_n {
                        dup_of_followed = true;
                        break;
                    }
                    k += 1;
                }
                if !dup_of_followed {
                    slot_heads.push(n_i);
                }
            }
            pos += 1;
        }

        let tail_i = if order.is_empty() {
            None
        } else {
            order.get(order.len() - 1).copied()
        };
        let mut differ = false;
        let mut hi = 0;
        while hi < slot_heads.len() && !differ {
            let xi = *slot_heads.at(hi);
            let hx = m_hashes.at(xi);
            let mut hj = hi + 1;
            while hj < slot_heads.len() {
                let yi = *slot_heads.at(hj);
                if hx != m_hashes.at(yi) {
                    differ = true;
                    break;
                }
                hj += 1;
            }
            hi += 1;
        }

        // Apply updated links and conflict flags via concrete `oi` index
        // matching (avoids symbolic `&mut out[oidx]` pointer aliasing in CBMC).
        let mut oi = 0;
        while oi < out_len {
            let mut matched: Option<usize> = None;
            let mut mi = 0;
            while mi < mlen {
                if *member_out_idxs.at(mi) == oi {
                    matched = Some(mi);
                    break;
                }
                mi += 1;
            }
            if let Some(n_i) = matched {
                let n_id = *m_ids.at(n_i);
                let w = *m_over.at(n_i);
                let prev = *link_prev.at(n_i);
                let next = *link_next.at(n_i);
                let next_created = next.map_or_else(H::Time::default, |x| match member_idx_of(x) {
                    Some(k) => *m_created.at(k),
                    None => h.id_created_secs(x),
                });
                let is_flagged = differ && Some(n_i) != tail_i && list_contains(&slot_heads, &n_i);
                let is_kept_flag = has_gone
                    && !*m_settled.at(n_i)
                    && *m_had_flag.at(n_i)
                    && next.is_some_and(|x| !out_has(x) && merged_after_of(x) == Some(n_id));

                let m = &mut out.at_mut(oi).1;
                m.supersedes = prev;
                m.merge_linked = if prev != w {
                    match w {
                        None => MergeLinked::UnlinkedNull,
                        Some(t) => MergeLinked::LinkedTo(t),
                    }
                } else {
                    MergeLinked::Absent
                };
                match next {
                    None => {
                        m.superseded_by = None;
                        m.invalid_at = None;
                    }
                    Some(x) => {
                        m.superseded_by = Some(x);
                        m.invalid_at = Some(next_created);
                    }
                }
                m.merge_conflict = is_kept_flag || is_flagged;
            }
            oi += 1;
        }
    }
}

fn rename_names<H: PureHasher>(out: &mut BigMap<H, H::Id, CoreRecord<H>>, h: &H) {
    let mut has_named = false;
    let mut idx = 0;
    while idx < out.len() {
        let kind = out.at(idx).1.kind;
        if matches!(kind, CoreKind::Task | CoreKind::Finding) {
            has_named = true;
            break;
        }
        idx += 1;
    }
    if !has_named {
        return;
    }

    for k in [CoreKind::Task, CoreKind::Finding] {
        let mut used: BigSet<H, H::Name> = OrdSet::new();
        let mut canons: BigSet<H, H::Name> = OrdSet::new();
        let mut idx = 0;
        while idx < out.len() {
            let m = &out.at(idx).1;
            if m.kind == k {
                if let Some(canon) = m.merge_name.clone().or_else(|| m.name.clone()) {
                    used.insert(canon.clone());
                    canons.insert(canon);
                }
            }
            idx += 1;
        }
        let mut ci = 0;
        while ci < canons.len() {
            let canon = canons.at(ci).clone();
            ci += 1;
            let mut n = 2u32;
            let mut seen_in_group = 0usize;
            let mut idx = 0;
            while idx < out.len() {
                let matches_group = {
                    let m = &out.at(idx).1;
                    m.kind == k && m.merge_name.as_ref().or(m.name.as_ref()) == Some(&canon)
                };
                if matches_group {
                    let m = &mut out.at_mut(idx).1;
                    if seen_in_group == 0 {
                        m.name = Some(canon.clone());
                        if m.merge_name.take().is_some() {
                            let hs = heads(m, h);
                            set_flag(m, &hs);
                        }
                    } else {
                        let name = loop {
                            let c = h.merge_rename(&canon, n);
                            n += 1;
                            if !used.contains(&c) {
                                break c;
                            }
                        };
                        used.insert(name.clone());
                        m.name = Some(name);
                        m.merge_name = Some(canon.clone());
                        m.merge_conflict = true;
                    }
                    seen_in_group += 1;
                }
                idx += 1;
            }
        }
    }
}

/// Deduplicate competing copies of the same `(thread, turn_id, part)` by
/// keeping the earliest id per part, preserving disjoint part numbers
/// (`RB-021.4`).
fn keep_one_turn_copy<H: PureHasher>(out: &mut BigMap<H, H::Id, CoreRecord<H>>) {
    let len = out.len();
    let mut keep = H::BigList::with_capacity(len);
    let mut any_dup = false;
    let mut idx = 0;
    while idx < len {
        let m = &out.at(idx).1;
        let mut dup = false;
        if m.kind == CoreKind::Turn {
            if let Some(t) = &m.turn {
                let mut prev_idx = 0;
                while prev_idx < idx {
                    let prev = &out.at(prev_idx).1;
                    if prev.kind == CoreKind::Turn
                        && prev.turn.as_ref() == Some(t)
                        && prev.part == m.part
                    {
                        dup = true;
                        break;
                    }
                    prev_idx += 1;
                }
            }
        }
        if dup {
            any_dup = true;
        }
        keep.push(!dup);
        idx += 1;
    }
    if any_dup {
        let mut k = 0;
        out.entries.retain_where(|_| {
            let ok = *keep.at(k);
            k += 1;
            ok
        });
    }
}

fn mark_older_deletes<H: PureHasher>(
    out: &mut BigMap<H, H::Id, CoreRecord<H>>,
    deleted: &[&BigSet<H, H::Id>; 2],
    has_dims: bool,
    h: &H,
) {
    if !has_dims || (deleted[0].is_empty() && deleted[1].is_empty()) {
        return;
    }
    let mut named: BigSet<H, H::Id> = OrdSet::new();
    let mut idx = 0;
    while idx < out.len() {
        let m = &out.at(idx).1;
        if m.kind == CoreKind::Tombstone {
            if let Some(t) = m.tombstone_of {
                named.insert(t);
            }
        }
        idx += 1;
    }
    for set in deleted {
        let mut i = 0;
        while i < set.len() {
            let d = *set.at(i);
            i += 1;
            let id = h.older_delete_id(d);
            if named.contains(&d) || out.contains_key(&d) || out.contains_key(&id) {
                continue;
            }
            let secs = h.id_created_secs(d);
            let mut m =
                CoreRecord::minimal(id, CoreKind::Tombstone, secs, h.empty_tombstone_payload());
            m.tombstone_of = Some(d);
            out.insert(id, m);
        }
    }
}

fn keep_one_tombstone<H: PureHasher>(out: &mut BigMap<H, H::Id, CoreRecord<H>>, h: &H) {
    let len = out.len();
    let mut keep = H::BigList::with_capacity(len);
    let mut any_beaten = false;
    let mut idx = 0;
    while idx < len {
        let &(id, ref m) = out.at(idx);
        let mut beaten = false;
        if m.kind == CoreKind::Tombstone {
            if let Some(target) = m.tombstone_of {
                let my_key = (number(m, h), id);
                let mut j = 0;
                while j < len {
                    if j != idx {
                        let &(oid, ref om) = out.at(j);
                        if om.kind == CoreKind::Tombstone
                            && om.tombstone_of == Some(target)
                            && (number(om, h), oid) > my_key
                        {
                            beaten = true;
                            break;
                        }
                    }
                    j += 1;
                }
            }
        }
        if beaten {
            any_beaten = true;
        }
        keep.push(!beaten);
        idx += 1;
    }
    if any_beaten {
        let mut k = 0;
        out.entries.retain_where(|_| {
            let ok = *keep.at(k);
            k += 1;
            ok
        });
    }
}

fn name_final_versions<H: PureHasher>(
    out: &mut BigMap<H, H::Id, CoreRecord<H>>,
    sides: &[Side<'_, H>; 2],
    h: &H,
) {
    let mut any_held = false;
    for s in sides {
        if list_contains(&s.held_mask, &true) {
            any_held = true;
            break;
        }
    }
    if !any_held {
        return;
    }
    let unmarked = |x: &CoreRecord<H>| {
        let mut c = x.clone();
        c.superseded_by = None;
        c.invalid_at = None;
        c
    };
    let names_itself = |x: &CoreRecord<H>| {
        let older_mark = matches!(x.kind, CoreKind::Fact | CoreKind::Manifest)
            && x.slot.is_some()
            && x.superseded_by.is_some()
            && x.ver.is_some_and(|v| {
                let v = h.ver_clear_merged(v);
                v != h.version_hash(x) && v == h.version_hash(&unmarked(x))
            });
        !older_mark
    };
    let mut idx = 0;
    while idx < out.len() {
        let (id, m) = out.at_mut(idx);
        idx += 1;
        let id = *id;
        if m.merge_source.is_some() {
            continue;
        }
        let Some(st) = m.hlc else {
            continue;
        };
        let in0 = sides[0].held_get(id);
        let in1 = sides[1].held_get(id);
        if in0.is_none() && in1.is_none() {
            continue;
        }
        let in0_match = in0.filter(|x| h.same_core(x, m) && names_itself(x));
        if let Some(x) = in0_match {
            if m.ver == x.ver && m.hlc_prev == x.hlc_prev {
                continue;
            }
        } else if in0.is_none() {
            if let Some(x) = in1 {
                if h.same_record(m, x) && names_itself(x) {
                    continue;
                }
            }
        }
        let mut prev = m.hlc_prev.clone();
        let matching = if let Some(x) = in0_match {
            Some(x)
        } else {
            in1.filter(|x| h.same_core(x, m) && names_itself(x))
        };
        let v = match matching {
            Some(x) => match x.ver {
                Some(v) => v,
                None => continue,
            },
            None => {
                let vh = h.version_hash(m);
                let real = prev.contains(&(st, vh))
                    || in0.is_some_and(|x| version(x) == Some((st, vh)))
                    || in1.is_some_and(|x| version(x) == Some((st, vh)));
                if real {
                    vh
                } else {
                    h.ver_mark_merged(vh)
                }
            }
        };
        let old = version(m);
        if old.map(|o| o.1) == Some(v) {
            continue;
        }
        if let Some((os, ov)) = old {
            if !h.ver_is_merged(ov) {
                prev.insert((os, ov));
            }
        }
        prev.remove(&(st, v));
        m.ver = Some(v);
        set_hlc_prev(m, prev);
    }
}

/// Pure merge transition combining two [`CoreState`] replicas at `now_ms`,
/// implementing the exact rules of `store::merge::merge_core`.
pub fn merge_states<H: PureHasher>(
    a: &CoreState<H>,
    b: &CoreState<H>,
    now_ms: H::Stamp,
    h: &H,
) -> CoreState<H> {
    merge_inner(
        &a.records, &a.deleted, a.has_dims, &b.records, &b.deleted, b.has_dims, now_ms, h,
    )
}

#[allow(clippy::too_many_arguments)]
fn merge_inner<H: PureHasher>(
    a_records: &BigMap<H, H::Id, CoreRecord<H>>,
    a_deleted: &BigSet<H, H::Id>,
    a_has_dims: bool,
    b_records: &BigMap<H, H::Id, CoreRecord<H>>,
    b_deleted: &BigSet<H, H::Id>,
    b_has_dims: bool,
    now_ms: H::Stamp,
    h: &H,
) -> CoreState<H> {
    let total_cap = a_records.len() + b_records.len() + a_deleted.len() + b_deleted.len();

    // (0) & (1) Expiry/compaction filter + deletes first, by id, with no clock.
    let mut removed: H::BigList<H::Id> = H::BigList::with_capacity(total_cap);
    let mut removed_turns: H::BigList<H::Turn> = H::BigList::with_capacity(total_cap);
    let mut saved_again: H::BigList<H::Id> = H::BigList::with_capacity(total_cap);
    let mut kept_copies: H::BigList<H::Id> = H::BigList::with_capacity(total_cap);

    let inputs = [a_records, b_records];
    let deleted_sets = [a_deleted, b_deleted];
    let mut any_keyed = false;
    let mut any_named = false;
    let mut any_turn = false;
    let mut any_tombstone = !a_deleted.is_empty() || !b_deleted.is_empty();
    let mut live_flags: [H::BigList<bool>; 2] = [
        H::BigList::with_capacity(a_records.len()),
        H::BigList::with_capacity(b_records.len()),
    ];
    for i in 0..2 {
        let side_len = inputs[i].len();
        let mut has_tombstones = false;
        let mut idx = 0;
        while idx < side_len {
            let m = &inputs[i].at(idx).1;
            if m.slot.is_some() {
                any_keyed = true;
            }
            if matches!(m.kind, CoreKind::Task | CoreKind::Finding) {
                any_named = true;
            }
            if m.kind == CoreKind::Turn {
                any_turn = true;
            }
            if m.kind == CoreKind::Tombstone {
                any_tombstone = true;
            }
            let live = !is_expired(m, now_ms, h) && !compact_drops(m, now_ms, h);
            if live && m.kind == CoreKind::Tombstone {
                has_tombstones = true;
            }
            live_flags[i].push(live);
            idx += 1;
        }
        let is_live_in = |target: H::Id| -> bool {
            let mut k = 0;
            while k < side_len {
                if inputs[i].at(k).0 == target {
                    return *live_flags[i].at(k);
                }
                k += 1;
            }
            false
        };
        let mut di = 0;
        while di < deleted_sets[i].len() {
            let d = *deleted_sets[i].at(di);
            if !is_live_in(d) {
                removed.push(d);
            }
            di += 1;
        }
        if has_tombstones {
            let mut side_removed_ids: H::BigList<H::Id> = H::BigList::with_capacity(side_len);
            let mut side_removed_turns: H::BigList<H::Turn> = H::BigList::with_capacity(side_len);
            let mut idx = 0;
            while idx < side_len {
                if *live_flags[i].at(idx) {
                    let t = &inputs[i].at(idx).1;
                    if t.kind == CoreKind::Tombstone {
                        if let Some(x) = t.tombstone_of {
                            if !is_live_in(x) {
                                removed.push(x);
                                side_removed_ids.push(x);
                                if let Some(turn) = &t.tombstone_thread_turn {
                                    removed_turns.push(turn.clone());
                                    side_removed_turns.push(turn.clone());
                                }
                            }
                        }
                    }
                }
                idx += 1;
            }
            if !side_removed_ids.is_empty() || !side_removed_turns.is_empty() {
                let mut idx = 0;
                while idx < side_len {
                    if *live_flags[i].at(idx) {
                        let &(rid, ref rm) = inputs[i].at(idx);
                        if let Some(s) = rm.merge_source {
                            if list_contains(&side_removed_ids, &s) && pristine_copy(rm, h) {
                                kept_copies.push(rid);
                            }
                        }
                        if rm.kind == CoreKind::Turn {
                            if let Some(turn) = &rm.turn {
                                if list_contains(&side_removed_turns, turn) {
                                    saved_again.push(rid);
                                }
                            }
                        }
                    }
                    idx += 1;
                }
            }
        }
    }

    let any_gone = !removed.is_empty() || !removed_turns.is_empty();
    let gone = |m: &CoreRecord<H>| {
        any_gone
            && (list_contains(&removed, &m.id)
                || (!list_contains(&kept_copies, &m.id)
                    && m.merge_source.is_some_and(|s| list_contains(&removed, &s)))
                || (m.kind == CoreKind::Turn
                    && !list_contains(&saved_again, &m.id)
                    && m.turn
                        .as_ref()
                        .is_some_and(|t| list_contains(&removed_turns, t))))
    };

    let track_held = any_keyed || any_named;
    let mut kept_mask: [H::BigList<bool>; 2] = [
        H::BigList::with_capacity(a_records.len()),
        H::BigList::with_capacity(b_records.len()),
    ];
    let mut sides: [Side<'_, H>; 2] = [
        Side {
            records: a_records,
            held_mask: H::BigList::with_capacity(if track_held { a_records.len() } else { 0 }),
            marks: H::BigList::with_capacity(if any_keyed { a_records.len() } else { 0 }),
        },
        Side {
            records: b_records,
            held_mask: H::BigList::with_capacity(if track_held { b_records.len() } else { 0 }),
            marks: H::BigList::with_capacity(if any_keyed { b_records.len() } else { 0 }),
        },
    ];
    let mut any_dropped = false;
    for i in 0..2 {
        let mut idx = 0;
        while idx < inputs[i].len() {
            let &(id, ref m) = inputs[i].at(idx);
            let keep = *live_flags[i].at(idx) && (m.kind == CoreKind::Tombstone || !gone(m));
            if !keep {
                any_dropped = true;
            }
            kept_mask[i].push(keep);
            if track_held {
                sides[i].held_mask.push(false);
            }
            if any_keyed && keep {
                if let Some(t) = m.superseded_by {
                    sides[i].marks.push((id, t));
                }
            }
            idx += 1;
        }
    }

    // (3) Per-id resolution directly over the two sorted inputs.
    let mut out: BigMap<H, H::Id, CoreRecord<H>> = OrdMap::with_capacity(total_cap + 4);
    let mut copies: H::SmallList<CoreRecord<H>> = H::SmallList::with_capacity(total_cap);
    let (mut ia, mut ib) = (0usize, 0usize);
    let (alen, blen) = (a_records.len(), b_records.len());
    while ia < alen || ib < blen {
        if any_dropped {
            while ia < alen && !*kept_mask[0].at(ia) {
                ia += 1;
            }
            while ib < blen && !*kept_mask[1].at(ib) {
                ib += 1;
            }
        }
        let pick = match (a_records.get_index(ia), b_records.get_index(ib)) {
            (Some((ka, _)), Some((kb, _))) => ka.cmp(kb),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => break,
        };
        match pick {
            Ordering::Equal => {
                let idx_a = ia;
                let idx_b = ib;
                let &(id, ref x) = a_records.at(idx_a);
                let (_, y) = b_records.at(idx_b);
                ia += 1;
                ib += 1;
                if pristine_copy(x, h) && pristine_copy(y, h) {
                    if core::ptr::eq(x, y) || h.same_record(x, y) {
                        copies.push(x.clone());
                    } else if x.merge_source == y.merge_source && h.group_hash(x) == h.group_hash(y)
                    {
                        let (mut rep, other) = if h.core_cmp(x, y) == Ordering::Greater {
                            (x.clone(), y)
                        } else {
                            (y.clone(), x)
                        };
                        let mut hi = 0;
                        while hi < other.merge_heads.len() {
                            rep.merge_heads.insert(*other.merge_heads.at(hi));
                            hi += 1;
                        }
                        copies.push(rep);
                    } else {
                        copies.push(x.clone());
                        copies.push(y.clone());
                    }
                    continue;
                }
                if x.kind == CoreKind::Local {
                    out.push_sorted(id, x.clone());
                    continue;
                }
                if core::ptr::eq(x, y) || h.same_record(x, y) {
                    let mut body = x.clone();
                    if track_held && changed_later(x) {
                        *sides[0].held_mask.at_mut(idx_a) = true;
                    }
                    body.accessed_at = x.accessed_at.max(y.accessed_at);
                    body.access_count = x.access_count.max(y.access_count);
                    out.push_sorted(id, body);
                    continue;
                }
                let r = resolve(x, y, h);
                if let Some(c) = r.copy {
                    copies.push(c);
                }
                out.push_sorted(id, r.body);
                if track_held {
                    *sides[0].held_mask.at_mut(idx_a) = true;
                    *sides[1].held_mask.at_mut(idx_b) = true;
                }
            }
            Ordering::Less => {
                let idx_a = ia;
                let &(id, ref x) = a_records.at(idx_a);
                ia += 1;
                if pristine_copy(x, h) {
                    copies.push(x.clone());
                    continue;
                }
                if track_held && changed_later(x) {
                    *sides[0].held_mask.at_mut(idx_a) = true;
                }
                out.push_sorted(id, x.clone());
            }
            Ordering::Greater => {
                let idx_b = ib;
                let &(id, ref y) = b_records.at(idx_b);
                ib += 1;
                if y.kind == CoreKind::Local {
                    continue;
                }
                if pristine_copy(y, h) {
                    copies.push(y.clone());
                    continue;
                }
                if track_held && changed_later(y) {
                    *sides[1].held_mask.at_mut(idx_b) = true;
                }
                out.push_sorted(id, y.clone());
            }
        }
    }

    // Conflict copies rebuild: flat two-pass grouping over `copies` by
    // `(merge_source, group_hash)` (avoids 4-deep nested loops in CBMC).
    if !copies.is_empty() {
        let mut group_keys: H::BigList<(H::Id, H::GroupHash)> =
            H::BigList::with_capacity(copies.len());
        let mut group_rep: H::BigList<usize> = H::BigList::with_capacity(copies.len());
        let mut group_orphan_heads: H::BigList<SmallSet<H, Head<H>>> =
            H::BigList::with_capacity(copies.len());
        let mut ci = 0;
        while ci < copies.len() {
            let c = copies.at(ci);
            if let Some(s) = c.merge_source {
                let g = h.group_hash(c);
                let mut found: Option<usize> = None;
                let mut gi = 0;
                while gi < group_keys.len() {
                    if *group_keys.at(gi) == (s, g) {
                        found = Some(gi);
                        break;
                    }
                    gi += 1;
                }
                let src_absent = !out.contains_key(&s);
                match found {
                    None => {
                        group_keys.push((s, g));
                        group_rep.push(ci);
                        if src_absent {
                            group_orphan_heads.push(heads(c, h));
                        } else {
                            group_orphan_heads.push(OrdSet::new());
                        }
                    }
                    Some(gi) => {
                        let cur_idx = *group_rep.at(gi);
                        let cur = copies.at(cur_idx);
                        if h.core_cmp(c, cur) == Ordering::Greater {
                            *group_rep.at_mut(gi) = ci;
                        }
                        if src_absent {
                            let target_heads = group_orphan_heads.at_mut(gi);
                            let chs = heads(c, h);
                            let mut hi = 0;
                            while hi < chs.len() {
                                target_heads.insert(*chs.at(hi));
                                hi += 1;
                            }
                        }
                    }
                }
            }
            ci += 1;
        }
        let mut gi = 0;
        while gi < group_keys.len() {
            let (s, g) = *group_keys.at(gi);
            let built = {
                let src = out.get(&s);
                let list: SmallSet<H, Head<H>> = match src {
                    Some(sr) => {
                        let hs = heads(sr, h);
                        let mut filtered: SmallSet<H, Head<H>> = OrdSet::new();
                        let mut hi = 0;
                        while hi < hs.len() {
                            let head = *hs.at(hi);
                            if head.2 == g {
                                filtered.push_sorted(head);
                            }
                            hi += 1;
                        }
                        filtered
                    }
                    None => group_orphan_heads.at(gi).clone(),
                };
                let own = src.map(|r| h.group_hash(r));
                if own != Some(g) && !list.is_empty() {
                    let rep = copies.get(*group_rep.at(gi)).expect("in bounds");
                    Some(build_copy(s, rep, &list, src, h))
                } else {
                    None
                }
            };
            if let Some(c) = built {
                if !list_contains(&removed, &c.id) {
                    out.insert(c.id, c);
                }
            }
            gi += 1;
        }
    }

    let has_dims = a_has_dims || b_has_dims;
    if any_keyed {
        relink_slots(&mut out, &sides, any_tombstone, h);
    }
    if any_named {
        rename_names(&mut out, h);
    }
    if any_turn {
        keep_one_turn_copy(&mut out);
    }
    if !a_deleted.is_empty() || !b_deleted.is_empty() {
        mark_older_deletes(&mut out, &deleted_sets, has_dims, h);
    }
    if any_tombstone {
        keep_one_tombstone(&mut out, h);
    }
    if any_keyed || any_named {
        name_final_versions(&mut out, &sides, h);
    }

    CoreState {
        records: out,
        deleted: OrdSet::new(),
        has_dims,
    }
}

/// Normalize a raw state (materializing older-build markerless deletes and
/// naming older-build in-place superseded marks once).
pub fn normalize<H: PureHasher>(s: &CoreState<H>, now_ms: H::Stamp, h: &H) -> CoreState<H> {
    merge_states(s, s, now_ms, h)
}

/// Apply an incremental [`Envelope`] to a local [`CoreState`] using the exact
/// same pure transition core as [`merge_states`].
pub fn apply_envelope<H: PureHasher>(
    local: &CoreState<H>,
    env: &Envelope<H>,
    now_ms: H::Stamp,
    h: &H,
) -> CoreState<H> {
    merge_inner(
        &local.records,
        &local.deleted,
        local.has_dims,
        &env.records,
        &env.deleted,
        local.has_dims,
        now_ms,
        h,
    )
}

/// Compute the union-find root index (`0..n`) for each record index in
/// `records`, partitioning records into atomic co-location groups without any
/// 2D list-of-lists allocations.
fn atomic_component_roots<H: PureHasher>(
    records: &BigMap<H, H::Id, CoreRecord<H>>,
) -> H::BigList<usize> {
    let n = records.len();
    let mut parent: H::BigList<usize> = H::BigList::with_capacity(n);
    let mut i = 0;
    while i < n {
        parent.push(i);
        i += 1;
    }
    if n <= 1 {
        return parent;
    }
    let find = |parent: &H::BigList<usize>, mut x: usize| -> usize {
        let mut steps = 0;
        while steps < n {
            let p = *parent.at(x);
            if p == x {
                return x;
            }
            x = p;
            steps += 1;
        }
        x
    };
    let shares_group = |a: &CoreRecord<H>, b: &CoreRecord<H>| -> bool {
        let touches_id = |r: &CoreRecord<H>, id: H::Id| -> bool {
            r.id == id
                || r.tombstone_of == Some(id)
                || r.merge_source == Some(id)
                || r.supersedes == Some(id)
                || r.superseded_by == Some(id)
                || r.merge_linked == MergeLinked::LinkedTo(id)
                || r.tombstone_supersedes == TombstoneSupersedes::Target(id)
                || r.tombstone_after == Some(id)
        };
        if touches_id(b, a.id) || touches_id(a, b.id) {
            return true;
        }
        if let Some(t) = a.tombstone_of {
            if touches_id(b, t) {
                return true;
            }
        }
        if let Some(s) = a.merge_source {
            if touches_id(b, s) {
                return true;
            }
        }
        let slot_a = a.slot.as_ref().or(a.tombstone_key.as_ref());
        let slot_b = b.slot.as_ref().or(b.tombstone_key.as_ref());
        if slot_a.is_some() && slot_a == slot_b {
            return true;
        }
        let turn_a = a.turn.as_ref().or(a.tombstone_thread_turn.as_ref());
        let turn_b = b.turn.as_ref().or(b.tombstone_thread_turn.as_ref());
        if turn_a.is_some() && turn_a == turn_b {
            return true;
        }
        if (a.kind == CoreKind::Task && b.kind == CoreKind::Task)
            || (a.kind == CoreKind::Finding && b.kind == CoreKind::Finding)
        {
            let ca = a.merge_name.as_ref().or(a.name.as_ref());
            let cb = b.merge_name.as_ref().or(b.name.as_ref());
            if ca.is_some() && ca == cb {
                return true;
            }
        }
        false
    };
    let mut i = 0;
    while i < n {
        let ra_rec = &records.at(i).1;
        let mut j = i + 1;
        while j < n {
            let rb_rec = &records.at(j).1;
            if shares_group(ra_rec, rb_rec) {
                let ra = find(&parent, i);
                let rb = find(&parent, j);
                if ra != rb {
                    if ra < rb {
                        *parent.at_mut(rb) = ra;
                    } else {
                        *parent.at_mut(ra) = rb;
                    }
                }
            }
            j += 1;
        }
        i += 1;
    }
    let mut roots: H::BigList<usize> = H::BigList::with_capacity(n);
    let mut i = 0;
    while i < n {
        roots.push(find(&parent, i));
        i += 1;
    }
    roots
}

/// Export the incremental change set of `replica` relative to a common
/// ancestor `since` (`export(B, since = S0)`).
pub fn export_envelope<H: PureHasher>(
    replica: &CoreState<H>,
    since: &CoreState<H>,
    h: &H,
) -> Envelope<H> {
    let mut pool: BigMap<H, H::Id, CoreRecord<H>> =
        OrdMap::with_capacity(replica.records.len() + 2);
    let mut idx = 0;
    while idx < replica.records.len() {
        let &(id, ref r) = replica.records.at(idx);
        if r.kind != CoreKind::Local {
            pool.push_sorted(id, r.clone());
        }
        idx += 1;
    }
    let mut unmaterialized_deleted: BigSet<H, H::Id> = OrdSet::new();

    let mut named: BigSet<H, H::Id> = OrdSet::new();
    let mut idx = 0;
    while idx < pool.len() {
        let m = &pool.at(idx).1;
        if m.kind == CoreKind::Tombstone {
            if let Some(t) = m.tombstone_of {
                named.insert(t);
            }
        }
        idx += 1;
    }
    let mut di = 0;
    while di < replica.deleted.len() {
        let d = *replica.deleted.at(di);
        di += 1;
        if named.contains(&d) || pool.contains_key(&d) {
            continue;
        }
        if replica.has_dims {
            let tid = h.older_delete_id(d);
            if !pool.contains_key(&tid) {
                let secs = h.id_created_secs(d);
                let mut m = CoreRecord::minimal(
                    tid,
                    CoreKind::Tombstone,
                    secs,
                    h.empty_tombstone_payload(),
                );
                m.tombstone_of = Some(d);
                pool.insert(tid, m);
            }
        } else if !since.deleted.contains(&d) {
            unmaterialized_deleted.insert(d);
        }
    }

    let n = pool.len();
    let mut dirty_idx: H::BigList<bool> = H::BigList::with_capacity(n);
    let mut idx = 0;
    while idx < n {
        let &(id, ref r) = pool.at(idx);
        let changed = match since.records.get(&id) {
            None => true,
            Some(old) => {
                !h.same_record(r, old)
                    || r.accessed_at != old.accessed_at
                    || r.access_count != old.access_count
            }
        };
        dirty_idx.push(changed);
        idx += 1;
    }

    let roots = atomic_component_roots(&pool);
    let mut records: BigMap<H, H::Id, CoreRecord<H>> = OrdMap::with_capacity(n);
    let mut idx = 0;
    while idx < n {
        let root = *roots.at(idx);
        let mut comp_dirty = false;
        let mut j = 0;
        while j < n {
            if *roots.at(j) == root && *dirty_idx.at(j) {
                comp_dirty = true;
                break;
            }
            j += 1;
        }
        if comp_dirty {
            let &(id, ref r) = pool.at(idx);
            records.push_sorted(id, r.clone());
        }
        idx += 1;
    }

    Envelope {
        records,
        deleted: unmaterialized_deleted,
    }
}

/// Split an [`Envelope`] into two envelopes `(e1, e2)` according to `to_second`,
/// preserving atomic co-location groups (`RB-021.4`, `RB-021.6`).
pub fn split_envelopes<H: PureHasher>(
    env: &Envelope<H>,
    mut to_second: impl FnMut(&CoreRecord<H>) -> bool,
) -> (Envelope<H>, Envelope<H>) {
    let mut e1 = Envelope::empty();
    let mut e2 = Envelope::empty();

    let n = env.records.len();
    let roots = atomic_component_roots(&env.records);
    let mut root_second: H::BigList<Option<bool>> = H::BigList::with_capacity(n);
    let mut i = 0;
    while i < n {
        root_second.push(None);
        i += 1;
    }
    let mut assigned_to_second: BigSet<H, H::Id> = OrdSet::new();
    let mut idx = 0;
    while idx < n {
        let root = *roots.at(idx);
        let second = match *root_second.at(root) {
            Some(v) => v,
            None => {
                let rep = &env.records.at(root).1;
                let v = to_second(rep);
                *root_second.at_mut(root) = Some(v);
                v
            }
        };
        let &(id, ref r) = env.records.at(idx);
        if second {
            e2.records.push_sorted(id, r.clone());
            assigned_to_second.insert(id);
        } else {
            e1.records.push_sorted(id, r.clone());
        }
        idx += 1;
    }
    let mut di = 0;
    while di < env.deleted.len() {
        let d = *env.deleted.at(di);
        if assigned_to_second.contains(&d) {
            e2.deleted.insert(d);
        } else {
            e1.deleted.insert(d);
        }
        di += 1;
    }
    (e1, e2)
}
