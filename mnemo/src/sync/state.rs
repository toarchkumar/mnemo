//! Sync state persisted inside the reserved `_mnemo.sync` cache namespace
//! (`RB-021.1`, `RB-021.2`, `RB-021.5`, `RB-021.7`, `REV-024.1`, `REV-024.3`).
//!
//! Storing sync metadata (including the 256-bit `group_key`) in `self.cache_dir`
//! under `_mnemo.sync` / `"state"` keeps it encrypted under the file's DEK,
//! invisible to every public API and older v9 build (`v0.11`–`v0.21.2`), and
//! excluded from PITR snapshots so `restore_to` never rewinds `local_seq`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::crypto::{self, KEY_LEN, SYNC_ID_LEN, TAG_LEN};
use crate::error::{MnemoError, Result};

/// Reserved cache namespace for per-brain sync state (`RB-021.1`).
pub(crate) const SYNC_NAMESPACE: &str = "_mnemo.sync";

/// Key within [`SYNC_NAMESPACE`] holding the serialized [`SyncState`].
pub(crate) const SYNC_STATE_KEY: &str = "state";

/// Current schema version of [`SyncState`] stored in `_mnemo.sync`.
pub const SYNC_STATE_SCHEMA_VERSION: u8 = 1;

/// Initial key epoch minted by `sync_init` (`RB-021.2`).
pub const INITIAL_KEY_EPOCH: u32 = 1;

/// Domain prefix for `bound_origin_hash` (`RB-021.5`).
const ORIGIN_HASH_DOMAIN: &[u8] = b"mnemo-sync-origin-v1\x00";

fn default_schema_version() -> u8 {
    SYNC_STATE_SCHEMA_VERSION
}

fn default_key_epoch() -> u32 {
    INITIAL_KEY_EPOCH
}

/// Encode bytes as lowercase hex.
pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decode a 32-char lowercase hex string into a 16-byte ID.
pub(crate) fn decode_hex_16(s: &str) -> Option<[u8; 16]> {
    let b = s.as_bytes();
    if b.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, chunk) in b.chunks_exact(2).enumerate() {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    }
}

/// The 16-char lowercase hex directory prefix for a sync group (`group_id[..8]`).
pub(crate) fn group_prefix(group_id: &[u8; SYNC_ID_LEN]) -> String {
    hex_encode(&group_id[..8])
}

/// The 32-char lowercase hex string for a 128-bit sync ID.
pub(crate) fn id_hex(id: &[u8; SYNC_ID_LEN]) -> String {
    hex_encode(id)
}

/// Binary byte serde helpers for MessagePack (`RB-021.7`): encode fixed arrays
/// and raw byte buffers as MessagePack `bin` rather than integer sequences,
/// while still accepting sequences on deserialize for defensive compatibility.
pub(crate) mod bin_serde {
    use std::collections::BTreeMap;
    use std::fmt;

    use serde::de::{self, MapAccess, SeqAccess, Visitor};
    use serde::ser::SerializeMap;
    use serde::{Deserializer, Serializer};
    use zeroize::Zeroizing;

    fn decode_fixed<const N: usize>(bytes: &[u8]) -> Result<[u8; N], String> {
        bytes
            .try_into()
            .map_err(|_| format!("expected {N} bytes, got {}", bytes.len()))
    }

    struct FixedBytesVisitor<const N: usize>;

    impl<'de, const N: usize> Visitor<'de> for FixedBytesVisitor<N> {
        type Value = [u8; N];

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "a {N}-byte binary blob")
        }

        fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
            decode_fixed::<N>(v).map_err(E::custom)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut buf = [0u8; N];
            for (i, slot) in buf.iter_mut().enumerate() {
                *slot = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(i, &self))?;
            }
            if seq.next_element::<u8>()?.is_some() {
                return Err(de::Error::invalid_length(N + 1, &self));
            }
            Ok(buf)
        }
    }

    pub(crate) mod bytes16 {
        use super::*;

        pub(crate) fn serialize<S: Serializer>(v: &[u8; 16], s: S) -> Result<S::Ok, S::Error> {
            s.serialize_bytes(v)
        }

        pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 16], D::Error> {
            d.deserialize_bytes(FixedBytesVisitor::<16>)
        }
    }

    pub(crate) mod zeroizing32 {
        use super::*;

        pub(crate) fn serialize<S: Serializer>(
            v: &Zeroizing<[u8; 32]>,
            s: S,
        ) -> Result<S::Ok, S::Error> {
            s.serialize_bytes(&v[..])
        }

        pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
            d: D,
        ) -> Result<Zeroizing<[u8; 32]>, D::Error> {
            d.deserialize_bytes(FixedBytesVisitor::<32>)
                .map(Zeroizing::new)
        }
    }

    pub(crate) mod opt_bytes32 {
        use super::*;

        struct OptBytes32Visitor;

        impl<'de> Visitor<'de> for OptBytes32Visitor {
            type Value = Option<[u8; 32]>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an optional 32-byte binary blob")
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_some<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                deserializer
                    .deserialize_bytes(FixedBytesVisitor::<32>)
                    .map(Some)
            }

            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                decode_fixed::<32>(v).map(Some).map_err(E::custom)
            }
        }

        pub(crate) fn serialize<S: Serializer>(
            v: &Option<[u8; 32]>,
            s: S,
        ) -> Result<S::Ok, S::Error> {
            match v {
                Some(arr) => s.serialize_bytes(arr),
                None => s.serialize_none(),
            }
        }

        pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
            d: D,
        ) -> Result<Option<[u8; 32]>, D::Error> {
            d.deserialize_option(OptBytes32Visitor)
        }
    }

    pub(crate) mod vec_bytes {
        use super::*;

        struct VecBytesVisitor;

        impl<'de> Visitor<'de> for VecBytesVisitor {
            type Value = Vec<u8>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a binary byte buffer")
            }

            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                Ok(v.to_vec())
            }

            fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> {
                Ok(v)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(4096));
                while let Some(b) = seq.next_element::<u8>()? {
                    out.push(b);
                }
                Ok(out)
            }
        }

        pub(crate) fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
            s.serialize_bytes(v)
        }

        pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
            d.deserialize_bytes(VecBytesVisitor)
        }
    }

    pub(crate) mod tag_map {
        use super::*;
        use serde::{Deserialize, Serialize};

        #[derive(Serialize, Deserialize)]
        #[serde(transparent)]
        struct Tag16(#[serde(with = "bytes16")] [u8; 16]);

        pub(crate) fn serialize<S: Serializer>(
            map: &BTreeMap<u64, [u8; 16]>,
            s: S,
        ) -> Result<S::Ok, S::Error> {
            let mut m = s.serialize_map(Some(map.len()))?;
            for (k, v) in map {
                m.serialize_entry(k, &Tag16(*v))?;
            }
            m.end()
        }

        struct TagMapVisitor;

        impl<'de> Visitor<'de> for TagMapVisitor {
            type Value = BTreeMap<u64, [u8; 16]>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map of u64 seq to 16-byte GCM tag")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut out = BTreeMap::new();
                while let Some((k, Tag16(v))) = access.next_entry::<u64, Tag16>()? {
                    out.insert(k, v);
                }
                Ok(out)
            }
        }

        pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
            d: D,
        ) -> Result<BTreeMap<u64, [u8; 16]>, D::Error> {
            d.deserialize_map(TagMapVisitor)
        }
    }
}

/// Human-readable peer metadata cached in `_mnemo.sync` (`REV-024.3`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerMeta {
    /// Last seen sender `device_label`, if any.
    #[serde(default)]
    pub label: Option<String>,
    /// Unix timestamp (seconds) of the last import from this peer, if any.
    #[serde(default)]
    pub last_imported_at: Option<i64>,
}

/// Local copy/move origin binding status (`RB-021.5`, `REV-024.1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncOriginStatus {
    /// `bound_origin_hash` matches the brain's current canonical path and host.
    Bound,
    /// `bound_origin_hash` is `None` (freshly cloned via `sync_clone` or produced
    /// by `merge_files`) and will bind cleanly on the first local sync operation.
    Unbound,
    /// `bound_origin_hash` differs from the current canonical path or host — the
    /// file was copied or moved; export is refused until `sync_new_replica` or
    /// `sync_rebind` runs.
    Mismatch,
}

/// Internal per-brain sync state stored in `_mnemo.sync` / `"state"` via
/// `rmp_serde::to_vec_named` (`RB-021.1`, `RB-021.7`).
///
/// Intentionally `pub(crate)` — callers outside the engine receive
/// [`SyncStateInfo`], which omits `group_key`.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct SyncState {
    #[serde(default = "default_schema_version")]
    pub(crate) schema_version: u8,
    #[serde(with = "bin_serde::bytes16")]
    pub(crate) group_id: [u8; SYNC_ID_LEN],
    #[serde(with = "bin_serde::zeroizing32")]
    pub(crate) group_key: Zeroizing<[u8; KEY_LEN]>,
    #[serde(default = "default_key_epoch")]
    pub(crate) key_epoch: u32,
    #[serde(with = "bin_serde::bytes16")]
    pub(crate) replica_id: [u8; SYNC_ID_LEN],
    #[serde(default)]
    pub(crate) local_seq: u64,
    #[serde(default)]
    pub(crate) device_label: Option<String>,
    /// Local-only sticky sync directory (`REV-024.1`), cleared on copy/move
    /// alongside `bound_origin_hash`.
    #[serde(default)]
    pub(crate) default_dir: Option<String>,
    /// Cached peer device labels (`replica_hex` -> [`PeerMeta`], `REV-024.3`).
    #[serde(default)]
    pub(crate) peer_labels: BTreeMap<String, PeerMeta>,
    /// Highest applied sequence number per peer replica (32-char lowercase hex
    /// keys, `RB-021.7`).
    #[serde(default)]
    pub(crate) version_vector: BTreeMap<String, u64>,
    /// Highest catalog generation (`wal_seq`) scanned by the last export.
    #[serde(default)]
    pub(crate) export_cursor: u64,
    /// `SHA-256("mnemo-sync-origin-v1\0" || group_id || replica_id || canonical_path || "\0" || host_id)`,
    /// or `None` on a freshly cloned / merged replica until first bind (`RB-021.5`, `REV-024.1`).
    #[serde(default, with = "bin_serde::opt_bytes32")]
    pub(crate) bound_origin_hash: Option<[u8; 32]>,
    /// Self-exported envelope GCM tags (`seq -> 16-byte tag`) for self-envelope
    /// verification on import (`RB-021.5`).
    #[serde(default, with = "bin_serde::tag_map")]
    pub(crate) self_tags: BTreeMap<u64, [u8; TAG_LEN]>,
    /// Record versions exported by this replica (`ulid_string -> sync_ver`, `RB-021.4`).
    #[serde(default)]
    pub(crate) exported: BTreeMap<String, u64>,
    /// Record versions imported from peers (`ulid_string -> sync_ver`, `RB-021.4`).
    #[serde(default)]
    pub(crate) imported: BTreeMap<String, u64>,
}

impl fmt::Debug for SyncState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncState")
            .field("schema_version", &self.schema_version)
            .field("group_id", &id_hex(&self.group_id))
            .field("group_key", &"<redacted>")
            .field("key_epoch", &self.key_epoch)
            .field("replica_id", &id_hex(&self.replica_id))
            .field("local_seq", &self.local_seq)
            .field("device_label", &self.device_label)
            .field("default_dir", &self.default_dir)
            .field("peer_labels", &self.peer_labels)
            .field("version_vector", &self.version_vector)
            .field("export_cursor", &self.export_cursor)
            .field("bound_origin_hash", &self.bound_origin_hash.is_some())
            .field("self_tags_len", &self.self_tags.len())
            .field("exported_len", &self.exported.len())
            .field("imported_len", &self.imported.len())
            .finish()
    }
}

impl SyncState {
    /// Mint a brand-new sync group and initial replica (`sync_init`).
    pub(crate) fn new_group(
        device_label: Option<String>,
        default_dir: Option<String>,
        brain_path: &Path,
    ) -> Result<Self> {
        let group_id = crypto::random_sync_id();
        let group_key = crypto::random_dek();
        let replica_id = crypto::random_sync_id();
        let bound_origin_hash = Some(compute_origin_hash(&group_id, &replica_id, brain_path)?);
        Ok(Self {
            schema_version: SYNC_STATE_SCHEMA_VERSION,
            group_id,
            group_key,
            key_epoch: INITIAL_KEY_EPOCH,
            replica_id,
            local_seq: 0,
            device_label,
            default_dir,
            peer_labels: BTreeMap::new(),
            version_vector: BTreeMap::new(),
            export_cursor: 0,
            bound_origin_hash,
            self_tags: BTreeMap::new(),
            exported: BTreeMap::new(),
            imported: BTreeMap::new(),
        })
    }

    /// Derive the ready-to-transfer sync state for `sync_clone` (`REV-024.1`):
    /// fresh `replica_id`, `local_seq = 0`, `version_vector` seeded with the
    /// source's `local_seq`, `bound_origin_hash = None`, `default_dir = None`,
    /// and `imported` seeded with the source's `exported ∪ imported` so already
    /// published records are not re-exported by the clone.
    pub(crate) fn for_clone(&self, new_label: Option<String>, now_secs: i64) -> Self {
        let mut replica_id = crypto::random_sync_id();
        while replica_id == self.replica_id {
            replica_id = crypto::random_sync_id();
        }
        let mut version_vector = self.version_vector.clone();
        let src_hex = id_hex(&self.replica_id);
        if self.local_seq > 0 {
            let entry = version_vector.entry(src_hex.clone()).or_insert(0);
            *entry = (*entry).max(self.local_seq);
        }
        let mut peer_labels = self.peer_labels.clone();
        if let Some(ref lbl) = self.device_label {
            peer_labels.insert(
                src_hex,
                PeerMeta {
                    label: Some(lbl.clone()),
                    last_imported_at: Some(now_secs),
                },
            );
        }
        let mut imported = self.imported.clone();
        for (id, &ver) in &self.exported {
            imported.insert(id.clone(), ver);
        }
        Self {
            schema_version: SYNC_STATE_SCHEMA_VERSION,
            group_id: self.group_id,
            group_key: self.group_key.clone(),
            key_epoch: self.key_epoch,
            replica_id,
            local_seq: 0,
            device_label: new_label,
            default_dir: None,
            peer_labels,
            version_vector,
            export_cursor: 0,
            bound_origin_hash: None,
            self_tags: BTreeMap::new(),
            exported: BTreeMap::new(),
            imported,
        }
    }

    /// Derive the sync state for a `merge_files` output (`RB-021.1`): refuses
    /// mismatched `group_id` / `group_key` / `key_epoch`, otherwise emits a
    /// fresh `replica_id`, `local_seq = 0`, `export_cursor = 0`,
    /// `bound_origin_hash = None`, `default_dir = None`, and elementwise-max
    /// `version_vector` including both inputs' `local_seq`s.
    pub(crate) fn for_merged(
        a: Option<&Self>,
        b: Option<&Self>,
        now_secs: i64,
    ) -> Result<Option<Self>> {
        let (base, other) = match (a, b) {
            (None, None) => return Ok(None),
            (Some(sa), None) => (sa, None),
            (None, Some(sb)) => (sb, None),
            (Some(sa), Some(sb)) => {
                if sa.group_id != sb.group_id {
                    return Err(MnemoError::Invalid(format!(
                        "merge refused: the inputs belong to different sync groups ({} and {})",
                        id_hex(&sa.group_id),
                        id_hex(&sb.group_id),
                    )));
                }
                if sa.group_key != sb.group_key || sa.key_epoch != sb.key_epoch {
                    return Err(MnemoError::Invalid(format!(
                        "merge refused: the inputs share sync group {} but have incompatible sync keys or key_epoch ({} vs {})",
                        id_hex(&sa.group_id),
                        sa.key_epoch,
                        sb.key_epoch,
                    )));
                }
                (sa, Some(sb))
            }
        };

        let mut replica_id = crypto::random_sync_id();
        while replica_id == base.replica_id || other.is_some_and(|o| replica_id == o.replica_id) {
            replica_id = crypto::random_sync_id();
        }

        let mut version_vector = BTreeMap::new();
        let mut peer_labels = BTreeMap::new();
        for side in [Some(base), other].into_iter().flatten() {
            for (k, &v) in &side.version_vector {
                let entry = version_vector.entry(k.clone()).or_insert(0);
                *entry = (*entry).max(v);
            }
            let rhex = id_hex(&side.replica_id);
            if side.local_seq > 0 {
                let entry = version_vector.entry(rhex.clone()).or_insert(0);
                *entry = (*entry).max(side.local_seq);
            }
            for (k, meta) in &side.peer_labels {
                peer_labels
                    .entry(k.clone())
                    .and_modify(|existing: &mut PeerMeta| {
                        if meta.last_imported_at >= existing.last_imported_at {
                            if meta.label.is_some() {
                                existing.label = meta.label.clone();
                            }
                            if meta.last_imported_at.is_some() {
                                existing.last_imported_at = meta.last_imported_at;
                            }
                        }
                    })
                    .or_insert_with(|| meta.clone());
            }
            if let Some(ref lbl) = side.device_label {
                peer_labels.insert(
                    rhex,
                    PeerMeta {
                        label: Some(lbl.clone()),
                        last_imported_at: Some(now_secs),
                    },
                );
            }
        }

        Ok(Some(Self {
            schema_version: SYNC_STATE_SCHEMA_VERSION,
            group_id: base.group_id,
            group_key: base.group_key.clone(),
            key_epoch: base.key_epoch,
            replica_id,
            local_seq: 0,
            device_label: None,
            default_dir: None,
            peer_labels,
            version_vector,
            export_cursor: 0,
            bound_origin_hash: None,
            self_tags: BTreeMap::new(),
            exported: BTreeMap::new(),
            imported: BTreeMap::new(),
        }))
    }

    /// Hook called by `Mnemo::apply_snapshot` (`RB-021.1`): reset `export_cursor`
    /// and `exported` tracking while keeping `local_seq` strictly monotonic so
    /// restored live records re-export under `local_seq + 1`.
    pub(crate) fn on_snapshot_restore(&mut self) {
        self.export_cursor = 0;
        self.exported.clear();
    }

    /// Serialize to named-map MessagePack (`rmp_serde::to_vec_named`).
    pub(crate) fn to_msgpack(&self) -> Result<Vec<u8>> {
        rmp_serde::to_vec_named(self).map_err(|e| MnemoError::Serialize(e.to_string()))
    }

    /// Deserialize from named-map MessagePack and validate schema invariants.
    pub(crate) fn from_msgpack(bytes: &[u8]) -> Result<Self> {
        let state: Self = rmp_serde::from_slice(bytes)
            .map_err(|e| MnemoError::Serialize(format!("malformed _mnemo.sync state: {e}")))?;
        if state.schema_version == 0 || state.schema_version > SYNC_STATE_SCHEMA_VERSION {
            return Err(MnemoError::Invalid(format!(
                "unsupported _mnemo.sync schema_version {} (this build supports 1..={SYNC_STATE_SCHEMA_VERSION}); upgrade mnemo",
                state.schema_version
            )));
        }
        if state.key_epoch == 0 {
            return Err(MnemoError::Invalid(
                "malformed _mnemo.sync state: key_epoch must be >= 1".into(),
            ));
        }
        for k in state.version_vector.keys() {
            if decode_hex_16(k).is_none() {
                return Err(MnemoError::Invalid(format!(
                    "malformed _mnemo.sync state: version_vector key {k:?} is not 32-char lowercase hex"
                )));
            }
        }
        Ok(state)
    }

    /// Check origin binding against `brain_path`.
    pub(crate) fn origin_status(&self, brain_path: &Path) -> Result<SyncOriginStatus> {
        match self.bound_origin_hash {
            None => Ok(SyncOriginStatus::Unbound),
            Some(bound) => {
                let current = compute_origin_hash(&self.group_id, &self.replica_id, brain_path)?;
                if current == bound {
                    Ok(SyncOriginStatus::Bound)
                } else {
                    Ok(SyncOriginStatus::Mismatch)
                }
            }
        }
    }

    /// Produce the public, secret-free [`SyncStateInfo`] view.
    pub(crate) fn to_info(&self, brain_path: &Path) -> Result<SyncStateInfo> {
        let mailbox = crypto::derive_mailbox_id(&self.group_id, &self.group_key);
        Ok(SyncStateInfo {
            schema_version: self.schema_version,
            group_id: id_hex(&self.group_id),
            group_prefix: group_prefix(&self.group_id),
            mailbox_id: hex_encode(&mailbox),
            key_epoch: self.key_epoch,
            replica_id: id_hex(&self.replica_id),
            local_seq: self.local_seq,
            device_label: self.device_label.clone(),
            default_dir: self.default_dir.clone(),
            peer_labels: self.peer_labels.clone(),
            version_vector: self.version_vector.clone(),
            export_cursor: self.export_cursor,
            origin_status: self.origin_status(brain_path)?,
        })
    }
}

/// Public, secret-free snapshot of a brain's sync configuration and cursors.
///
/// Never exposes `group_key`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStateInfo {
    /// Schema version of the stored sync state.
    pub schema_version: u8,
    /// 32-char lowercase hex sync group identifier.
    pub group_id: String,
    /// 16-char lowercase hex group directory prefix (`group_id[..8]`).
    pub group_prefix: String,
    /// 64-char lowercase hex HKDF-derived mailbox identifier.
    pub mailbox_id: String,
    /// Active key epoch (`>= 1`).
    pub key_epoch: u32,
    /// 32-char lowercase hex local replica identifier.
    pub replica_id: String,
    /// Highest sequence number exported by this replica (`0` if none yet).
    pub local_seq: u64,
    /// Optional human-readable label for this replica.
    pub device_label: Option<String>,
    /// Optional local-only sticky sync folder path (`REV-024.1`).
    pub default_dir: Option<String>,
    /// Known peer replica labels (`replica_hex -> PeerMeta`, `REV-024.3`).
    pub peer_labels: BTreeMap<String, PeerMeta>,
    /// Highest applied sequence number per peer replica (32-char lowercase hex keys).
    pub version_vector: BTreeMap<String, u64>,
    /// Highest catalog generation scanned by the last export.
    pub export_cursor: u64,
    /// Copy/move origin binding status (`RB-021.5`, `REV-024.1`).
    pub origin_status: SyncOriginStatus,
}

/// Compute `bound_origin_hash` for `(group_id, replica_id, brain_path)` on this host (`RB-021.5`).
pub(crate) fn compute_origin_hash(
    group_id: &[u8; SYNC_ID_LEN],
    replica_id: &[u8; SYNC_ID_LEN],
    brain_path: &Path,
) -> Result<[u8; 32]> {
    let canonical = canonical_brain_path(brain_path)?;
    let host = local_host_id();
    Ok(compute_origin_hash_parts(
        group_id,
        replica_id,
        canonical.to_string_lossy().as_ref(),
        host,
    ))
}

/// Pure helper computing `SHA-256("mnemo-sync-origin-v1\0" || group_id || replica_id || path || "\0" || host)`.
pub(crate) fn compute_origin_hash_parts(
    group_id: &[u8; SYNC_ID_LEN],
    replica_id: &[u8; SYNC_ID_LEN],
    canonical_path: &str,
    host_id: &str,
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(ORIGIN_HASH_DOMAIN);
    h.update(group_id);
    h.update(replica_id);
    h.update(canonical_path.as_bytes());
    h.update([0u8]);
    h.update(host_id.as_bytes());
    let d = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&d);
    out
}

fn canonical_brain_path(path: &Path) -> Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(p) => Ok(strip_windows_verbatim(&p)),
        Err(_) => {
            if path.is_absolute() {
                Ok(path.to_path_buf())
            } else {
                Ok(std::env::current_dir()?.join(path))
            }
        }
    }
}

fn strip_windows_verbatim(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.len() < 260 && rest.as_bytes().get(1) == Some(&b':') => {
            PathBuf::from(rest)
        }
        _ => p.to_path_buf(),
    }
}

/// Stable per-host identifier cached for the life of the process.
fn local_host_id() -> &'static str {
    static HOST_ID: OnceLock<String> = OnceLock::new();
    HOST_ID.get_or_init(detect_host_id).as_str()
}

fn detect_host_id() -> String {
    #[cfg(target_os = "linux")]
    {
        for p in [
            "/etc/machine-id",
            "/var/lib/dbus/machine-id",
            "/proc/sys/kernel/hostname",
        ] {
            if let Ok(s) = std::fs::read_to_string(p) {
                let t = s.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("/usr/sbin/ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    if let Some(rest) = line.split("\"IOPlatformUUID\"").nth(1) {
                        if let Some(val) = rest.split('"').nth(1) {
                            let t = val.trim();
                            if !t.is_empty() {
                                return t.to_string();
                            }
                        }
                    }
                }
            }
        }
        if let Ok(out) = std::process::Command::new("/bin/hostname").output() {
            if out.status.success() {
                let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !t.is_empty() {
                    return t;
                }
            }
        }
    }
    #[cfg(windows)]
    {
        if let Ok(name) = std::env::var("COMPUTERNAME") {
            let t = name.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown-host".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_state_msgpack_roundtrip_and_unknown_field_tolerance() {
        let mut state = SyncState {
            schema_version: 1,
            group_id: [0x11; 16],
            group_key: Zeroizing::new([0x22; 32]),
            key_epoch: 1,
            replica_id: [0x33; 16],
            local_seq: 7,
            device_label: Some("macbook-pro".into()),
            default_dir: Some("/tmp/sync".into()),
            peer_labels: BTreeMap::from([(
                id_hex(&[0x44; 16]),
                PeerMeta {
                    label: Some("linux-box".into()),
                    last_imported_at: Some(1_700_000_000),
                },
            )]),
            version_vector: BTreeMap::from([(id_hex(&[0x44; 16]), 5)]),
            export_cursor: 42,
            bound_origin_hash: Some([0x55; 32]),
            self_tags: BTreeMap::from([(1, [0x66; 16]), (7, [0x77; 16])]),
            exported: BTreeMap::from([("01TEST".into(), 99)]),
            imported: BTreeMap::from([("01PEER".into(), 100)]),
        };
        let bytes = state.to_msgpack().unwrap();
        // Debug redacts group_key.
        let dbg = format!("{state:?}");
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains("22222222"));

        let back = SyncState::from_msgpack(&bytes).unwrap();
        assert_eq!(back.schema_version, 1);
        assert_eq!(back.group_id, state.group_id);
        assert_eq!(back.group_key, state.group_key);
        assert_eq!(back.replica_id, state.replica_id);
        assert_eq!(back.local_seq, 7);
        assert_eq!(back.device_label.as_deref(), Some("macbook-pro"));
        assert_eq!(back.default_dir.as_deref(), Some("/tmp/sync"));
        assert_eq!(back.peer_labels, state.peer_labels);
        assert_eq!(back.version_vector, state.version_vector);
        assert_eq!(back.export_cursor, 42);
        assert_eq!(back.bound_origin_hash, Some([0x55; 32]));
        assert_eq!(back.self_tags, state.self_tags);
        assert_eq!(back.exported, state.exported);
        assert_eq!(back.imported, state.imported);

        // Fail fast on schema_version > 1.
        state.schema_version = 2;
        let future_bytes = state.to_msgpack().unwrap();
        let err = SyncState::from_msgpack(&future_bytes).unwrap_err();
        assert!(
            err.to_string().contains("schema_version 2") && err.to_string().contains("upgrade"),
            "{err}"
        );

        // Unknown future fields in a named map are ignored (no deny_unknown_fields).
        #[derive(Serialize)]
        struct FutureV1 {
            schema_version: u8,
            #[serde(with = "bin_serde::bytes16")]
            group_id: [u8; 16],
            #[serde(with = "bin_serde::zeroizing32")]
            group_key: Zeroizing<[u8; 32]>,
            key_epoch: u32,
            #[serde(with = "bin_serde::bytes16")]
            replica_id: [u8; 16],
            future_extension_field: String,
        }
        let ext = FutureV1 {
            schema_version: 1,
            group_id: [0xaa; 16],
            group_key: Zeroizing::new([0xbb; 32]),
            key_epoch: 1,
            replica_id: [0xcc; 16],
            future_extension_field: "ignored".into(),
        };
        let ext_bytes = rmp_serde::to_vec_named(&ext).unwrap();
        let decoded = SyncState::from_msgpack(&ext_bytes).unwrap();
        assert_eq!(decoded.group_id, [0xaa; 16]);
        assert_eq!(decoded.local_seq, 0);
        assert_eq!(decoded.bound_origin_hash, None);
    }

    #[test]
    fn binary_serde_uses_msgpack_bin_not_int_array() {
        let state = SyncState {
            schema_version: 1,
            group_id: [0x11; 16],
            group_key: Zeroizing::new([0x22; 32]),
            key_epoch: 1,
            replica_id: [0x33; 16],
            local_seq: 0,
            device_label: None,
            default_dir: None,
            peer_labels: BTreeMap::new(),
            version_vector: BTreeMap::new(),
            export_cursor: 0,
            bound_origin_hash: Some([0x55; 32]),
            self_tags: BTreeMap::new(),
            exported: BTreeMap::new(),
            imported: BTreeMap::new(),
        };
        let bytes = state.to_msgpack().unwrap();
        // MessagePack bin8 marker (0xc4) + length 16 (0x10) followed by 16 * 0x11.
        let mut expected_gid = vec![0xc4, 16];
        expected_gid.extend_from_slice(&[0x11; 16]);
        assert!(
            bytes.windows(expected_gid.len()).any(|w| w == expected_gid),
            "group_id should be serialized as MessagePack bin8"
        );
        let mut expected_key = vec![0xc4, 32];
        expected_key.extend_from_slice(&[0x22; 32]);
        assert!(
            bytes.windows(expected_key.len()).any(|w| w == expected_key),
            "group_key should be serialized as MessagePack bin8"
        );
    }
}
