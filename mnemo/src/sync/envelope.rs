//! `MNSYNC1` encrypted change-set envelope codec (`RB-021.3`, `RB-021.7`).
//!
//! Wire layout (little-endian):
//! ```text
//! magic b"MNSYNC1" (7B) | version u8=1 (1B) | flags u8=0 (1B)
//! | group_id (16B) | key_epoch u32 LE (4B) | replica_id (16B)
//! | seq u64 LE (8B, 1-based) | nonce (12B CSPRNG)
//! | AES-256-GCM( compressed_len:u32 LE || zstd(payload) || zero_pad )
//! | tag (16B)
//! ```
//!
//! The 65-byte header is passed verbatim as AES-256-GCM AAD. The total sealed
//! size is always a power of two in `[4096, 64 MiB]`. Every envelope carries
//! records of a single visibility scope (`R-004.5`), stored inside ciphertext
//! and verified per record on decode.

use std::collections::BTreeMap;
use std::io::Read;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use ulid::Ulid;

use crate::crypto::{self, KEY_LEN, NONCE_LEN, SYNC_ID_LEN, TAG_LEN};
use crate::embed::EmbedderIdentity;
use crate::error::{MnemoError, Result};
use crate::memory::{visibility_of, Memory, MemoryType, Scope, VISIBILITY_LEVELS};
use crate::sync::state::{bin_serde, decode_hex_16, id_hex};
use crate::veccol;

/// 7-byte magic prefix for `MNSYNC1` change-set envelopes.
pub const ENVELOPE_MAGIC: &[u8; 7] = b"MNSYNC1";

/// Envelope wire format version.
pub const ENVELOPE_VERSION: u8 = 1;

/// Envelope header flags in v1 (must be 0; non-zero is rejected on import).
pub const ENVELOPE_FLAGS_V1: u8 = 0;

/// Exact byte length of the authenticated cleartext header (AAD).
pub const ENVELOPE_HEADER_LEN: usize = 65;

/// Minimum sealed envelope size (4 KiB).
pub const ENVELOPE_MIN_BYTES: usize = 4096;

/// Maximum sealed envelope size (64 MiB).
pub const ENVELOPE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Target maximum uncompressed payload size per exported envelope chunk (8 MiB).
pub const ENVELOPE_TARGET_UNCOMPRESSED_BYTES: usize = 8 * 1024 * 1024;

/// Maximum decompressed payload size accepted on import (128 MiB).
pub const ENVELOPE_MAX_DECOMPRESSED_BYTES: usize = 128 * 1024 * 1024;

/// Current MessagePack schema version of [`EnvelopePayload`].
pub const ENVELOPE_PAYLOAD_SCHEMA_VERSION: u8 = 1;

/// Fixed sealed framing overhead: 65B header + 4B `compressed_len` + 16B GCM tag.
const ENVELOPE_OVERHEAD: usize = ENVELOPE_HEADER_LEN + 4 + TAG_LEN;

/// Maximum record dimensions accepted when decoding an untrusted payload.
const MAX_ENVELOPE_DIMENSIONS: usize = 65_536;

fn default_payload_schema_version() -> u8 {
    ENVELOPE_PAYLOAD_SCHEMA_VERSION
}

/// Authenticated 65-byte cleartext header of an `MNSYNC1` envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvelopeHeader {
    /// Wire format version (must be `1`).
    pub version: u8,
    /// Wire flags (must be `0` in v1).
    pub flags: u8,
    /// 128-bit sync group ID.
    pub group_id: [u8; SYNC_ID_LEN],
    /// Key epoch (`>= 1`).
    pub key_epoch: u32,
    /// 128-bit sender replica ID.
    pub replica_id: [u8; SYNC_ID_LEN],
    /// 1-based monotonic sequence number within `replica_id`.
    pub seq: u64,
    /// 96-bit CSPRNG AES-256-GCM nonce.
    pub nonce: [u8; NONCE_LEN],
}

impl EnvelopeHeader {
    /// Encode the 65-byte little-endian header (used verbatim as AES-256-GCM AAD).
    pub fn encode(&self) -> [u8; ENVELOPE_HEADER_LEN] {
        let mut out = [0u8; ENVELOPE_HEADER_LEN];
        out[0..7].copy_from_slice(ENVELOPE_MAGIC);
        out[7] = self.version;
        out[8] = self.flags;
        out[9..25].copy_from_slice(&self.group_id);
        out[25..29].copy_from_slice(&self.key_epoch.to_le_bytes());
        out[29..45].copy_from_slice(&self.replica_id);
        out[45..53].copy_from_slice(&self.seq.to_le_bytes());
        out[53..65].copy_from_slice(&self.nonce);
        out
    }

    /// Parse and validate the 65-byte header prefix from `buf`.
    pub fn parse(buf: &[u8]) -> Result<Self> {
        if buf.len() < ENVELOPE_HEADER_LEN {
            return Err(MnemoError::Invalid(format!(
                "sync envelope truncated: need at least {ENVELOPE_HEADER_LEN} header bytes, got {}",
                buf.len()
            )));
        }
        if &buf[0..7] != ENVELOPE_MAGIC {
            return Err(MnemoError::Invalid(
                "not a mnemo sync envelope (bad MNSYNC1 magic)".into(),
            ));
        }
        let version = buf[7];
        if version == 0 || version > ENVELOPE_VERSION {
            return Err(MnemoError::Invalid(format!(
                "unsupported sync envelope version {version} (this build supports 1..={ENVELOPE_VERSION}); upgrade mnemo"
            )));
        }
        let flags = buf[8];
        if flags != ENVELOPE_FLAGS_V1 {
            return Err(MnemoError::Invalid(format!(
                "sync envelope has unsupported non-zero flags ({flags:#04x}); upgrade mnemo or check for corruption"
            )));
        }
        let mut group_id = [0u8; SYNC_ID_LEN];
        group_id.copy_from_slice(&buf[9..25]);
        let key_epoch = u32::from_le_bytes([buf[25], buf[26], buf[27], buf[28]]);
        if key_epoch == 0 {
            return Err(MnemoError::Invalid(
                "sync envelope has invalid key_epoch 0 (must be >= 1)".into(),
            ));
        }
        let mut replica_id = [0u8; SYNC_ID_LEN];
        replica_id.copy_from_slice(&buf[29..45]);
        let seq = u64::from_le_bytes([
            buf[45], buf[46], buf[47], buf[48], buf[49], buf[50], buf[51], buf[52],
        ]);
        if seq == 0 {
            return Err(MnemoError::Invalid(
                "sync envelope has invalid seq 0 (sequence numbers are 1-based)".into(),
            ));
        }
        let mut nonce = [0u8; NONCE_LEN];
        nonce.copy_from_slice(&buf[53..65]);
        Ok(Self {
            version,
            flags,
            group_id,
            key_epoch,
            replica_id,
            seq,
            nonce,
        })
    }
}

/// Embedder identity carried inside an encrypted [`EnvelopePayload`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvelopeEmbedder {
    /// Embedder name / revision identifier.
    pub name: String,
    /// Vector dimensionality.
    pub dimensions: usize,
    /// Whether vectors are unit-normalized.
    pub normalize: bool,
    /// Query/document prompt convention (empty if symmetric).
    #[serde(default)]
    pub query_convention: String,
}

impl From<&EmbedderIdentity> for EnvelopeEmbedder {
    fn from(id: &EmbedderIdentity) -> Self {
        Self {
            name: id.name.clone(),
            dimensions: id.dimensions,
            normalize: id.normalize,
            query_convention: id.query_convention.clone(),
        }
    }
}

impl EnvelopeEmbedder {
    /// Convert back to [`EmbedderIdentity`].
    pub fn to_identity(&self) -> EmbedderIdentity {
        EmbedderIdentity {
            name: self.name.clone(),
            dimensions: self.dimensions,
            normalize: self.normalize,
            query_convention: self.query_convention.clone(),
        }
    }
}

/// Single record encoded inside an [`EnvelopePayload`] using binary MessagePack
/// blobs for the 16-byte ULID and vector bytes (`RB-021.7`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnvelopeRecord {
    /// 128-bit ULID in big-endian bytes (binary MessagePack `bin`).
    #[serde(with = "bin_serde::bytes16")]
    pub id: [u8; 16],
    /// Record text content (empty for tombstones).
    pub content: String,
    /// Memory type (`semantic`, `episodic`, `procedural`, `working`).
    pub memory_type: MemoryType,
    /// Raw little-endian `f32` bytes (when `payload.float_vectors == true`) or
    /// little-endian IEEE 754 `f16` bytes (when `payload.float_vectors == false`).
    #[serde(with = "bin_serde::vec_bytes")]
    pub vector_bytes: Vec<u8>,
    /// Record scope (`Personal` or `Shared`).
    pub scope: Scope,
    /// Owning agent ID.
    #[serde(default)]
    pub agent_id: String,
    /// Optional session ID.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Importance weight.
    pub importance: f32,
    /// Creation timestamp (Unix seconds).
    pub created_at: i64,
    /// Optional TTL in seconds.
    #[serde(default)]
    pub ttl_secs: Option<i64>,
    /// Record metadata map (including `_mnemo.*` keys).
    #[serde(default)]
    pub metadata: Map<String, Value>,
}

impl EnvelopeRecord {
    /// Encode a [`Memory`] into an [`EnvelopeRecord`].
    pub fn from_memory(m: &Memory, dimensions: usize, float_vectors: bool) -> Result<Self> {
        if m.vector.len() != dimensions {
            return Err(MnemoError::DimensionMismatch {
                expected: dimensions,
                got: m.vector.len(),
            });
        }
        let vector_bytes = encode_vector_bytes(&m.vector, float_vectors);
        Ok(Self {
            id: m.id.0.to_be_bytes(),
            content: m.content.clone(),
            memory_type: m.memory_type,
            vector_bytes,
            scope: m.scope,
            agent_id: m.agent_id.clone(),
            session_id: m.session_id.clone(),
            importance: m.importance,
            created_at: m.created_at,
            ttl_secs: m.ttl_secs,
            metadata: m.metadata.clone(),
        })
    }

    /// Decode back into a [`Memory`], verifying exact vector byte length.
    pub fn to_memory(&self, dimensions: usize, float_vectors: bool) -> Result<Memory> {
        let vector = decode_vector_bytes(&self.vector_bytes, dimensions, float_vectors)?;
        let id = Ulid(u128::from_be_bytes(self.id));
        Ok(Memory {
            id,
            content: self.content.clone(),
            memory_type: self.memory_type,
            vector,
            scope: self.scope,
            agent_id: self.agent_id.clone(),
            session_id: self.session_id.clone(),
            importance: self.importance,
            created_at: self.created_at,
            accessed_at: self.created_at,
            access_count: 0,
            ttl_secs: self.ttl_secs,
            metadata: self.metadata.clone(),
        })
    }
}

/// Encrypted inner payload of an `MNSYNC1` envelope, encoded with
/// `rmp_serde::to_vec_named` (no `deny_unknown_fields`, `#[serde(default)]` on
/// optional fields, binary serde for IDs and vectors).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnvelopePayload {
    /// Schema version (`1`).
    #[serde(default = "default_payload_schema_version")]
    pub schema_version: u8,
    /// Visibility scope shared by EVERY record in this envelope (`public`,
    /// `team`, or `private`; `R-004.5`).
    pub visibility: String,
    /// Vector dimensionality of the source brain.
    pub dimensions: u32,
    /// Embedder identity of the source brain, if recorded.
    #[serde(default)]
    pub embedder: Option<EnvelopeEmbedder>,
    /// Whether `vector_bytes` carries full `f32` (`true`) or `f16` (`false`)
    /// values (`RB-021.7`).
    #[serde(default)]
    pub float_vectors: bool,
    /// Optional human-readable device label of the sending replica (`REV-024.3`).
    #[serde(default)]
    pub device_label: Option<String>,
    /// Sender's version vector at the time of export (32-char lowercase hex keys).
    #[serde(default)]
    pub since_vector: BTreeMap<String, u64>,
    /// Synced records and tombstones, all matching `visibility`.
    #[serde(default)]
    pub records: Vec<EnvelopeRecord>,
}

/// Sealed `MNSYNC1` envelope ready to write to disk.
#[derive(Clone, Debug)]
pub struct SealedEnvelope {
    /// The 65-byte authenticated header.
    pub header: EnvelopeHeader,
    /// Complete power-of-two sealed bytes (`[4096, 64 MiB]`).
    pub bytes: Vec<u8>,
    /// 16-byte AES-256-GCM authentication tag (trailing 16 bytes of `bytes`).
    pub tag: [u8; TAG_LEN],
    /// Uncompressed MessagePack payload size in bytes.
    pub uncompressed_bytes: usize,
    /// Zstd-compressed payload size in bytes.
    pub compressed_bytes: usize,
}

/// Decrypted and validated `MNSYNC1` envelope.
#[derive(Clone, Debug)]
pub struct OpenedEnvelope {
    /// Authenticated 65-byte header.
    pub header: EnvelopeHeader,
    /// 16-byte AES-256-GCM authentication tag verified on open.
    pub tag: [u8; TAG_LEN],
    /// Decoded inner payload metadata.
    pub payload: EnvelopePayload,
    /// Validated [`Memory`] records (every record verified against
    /// `payload.visibility` and `payload.dimensions`).
    pub memories: Vec<Memory>,
}

/// Encode `f32` vector into LE `f32` bytes (`float_vectors = true`) or LE `f16`
/// bytes (`float_vectors = false`).
pub(crate) fn encode_vector_bytes(vec: &[f32], float_vectors: bool) -> Vec<u8> {
    if float_vectors {
        let mut out = Vec::with_capacity(vec.len() * 4);
        for &x in vec {
            out.extend_from_slice(&x.to_le_bytes());
        }
        out
    } else {
        let mut out = Vec::with_capacity(vec.len() * 2);
        for &x in vec {
            out.extend_from_slice(&veccol::f32_to_f16(x).to_le_bytes());
        }
        out
    }
}

/// Decode LE `f32` or `f16` vector bytes, rejecting length mismatches.
pub(crate) fn decode_vector_bytes(
    bytes: &[u8],
    dimensions: usize,
    float_vectors: bool,
) -> Result<Vec<f32>> {
    let elem_bytes = if float_vectors { 4 } else { 2 };
    let expected = dimensions
        .checked_mul(elem_bytes)
        .ok_or_else(|| MnemoError::Invalid("sync envelope vector dimensions overflow".into()))?;
    if bytes.len() != expected {
        return Err(MnemoError::Invalid(format!(
            "sync envelope record vector length mismatch: expected {expected} bytes ({dimensions} dims, float_vectors={float_vectors}), got {}",
            bytes.len()
        )));
    }
    if float_vectors {
        let mut out = Vec::with_capacity(dimensions);
        for c in bytes.chunks_exact(4) {
            out.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        }
        Ok(out)
    } else {
        let mut out = Vec::with_capacity(dimensions);
        for c in bytes.chunks_exact(2) {
            out.push(veccol::f16_to_f32(u16::from_le_bytes([c[0], c[1]])));
        }
        Ok(out)
    }
}

/// Seal `payload` under `header` and `sync_key` into a power-of-two `MNSYNC1`
/// envelope in `[4096, 64 MiB]` (`RB-021.3`).
pub fn seal_envelope(
    header: &EnvelopeHeader,
    payload: &EnvelopePayload,
    sync_key: &[u8; KEY_LEN],
) -> Result<SealedEnvelope> {
    // Validate header invariants before sealing.
    if header.version != ENVELOPE_VERSION {
        return Err(MnemoError::Invalid(format!(
            "unsupported sync envelope version {} (this build supports 1..={ENVELOPE_VERSION}); upgrade mnemo",
            header.version
        )));
    }
    if header.flags != ENVELOPE_FLAGS_V1 {
        return Err(MnemoError::Invalid(format!(
            "sync envelope v1 requires flags == 0, got {:#04x}",
            header.flags
        )));
    }
    if header.key_epoch == 0 {
        return Err(MnemoError::Invalid(
            "sync envelope key_epoch must be >= 1".into(),
        ));
    }
    if header.seq == 0 {
        return Err(MnemoError::Invalid("sync envelope seq must be >= 1".into()));
    }
    validate_payload_before_seal(payload)?;

    let raw = rmp_serde::to_vec_named(payload).map_err(|e| MnemoError::Serialize(e.to_string()))?;
    if raw.len() > ENVELOPE_MAX_DECOMPRESSED_BYTES {
        return Err(MnemoError::Invalid(format!(
            "sync envelope uncompressed payload ({} bytes) exceeds 128 MiB limit",
            raw.len()
        )));
    }
    let compressed = zstd::stream::encode_all(&raw[..], 3)
        .map_err(|e| MnemoError::Invalid(format!("zstd compress sync envelope failed: {e}")))?;
    let comp_len_u32 = u32::try_from(compressed.len()).map_err(|_| {
        MnemoError::Invalid("sync envelope compressed payload exceeds u32::MAX".into())
    })?;
    let unpadded = ENVELOPE_OVERHEAD
        .checked_add(compressed.len())
        .ok_or_else(|| MnemoError::Invalid("sync envelope size overflow".into()))?;
    if unpadded > ENVELOPE_MAX_BYTES {
        return Err(MnemoError::Invalid(format!(
            "sync envelope sealed size ({unpadded} bytes unpadded) exceeds 64 MiB limit; chunk the export"
        )));
    }
    let sealed_len = unpadded.max(ENVELOPE_MIN_BYTES).next_power_of_two();
    debug_assert!((ENVELOPE_MIN_BYTES..=ENVELOPE_MAX_BYTES).contains(&sealed_len));

    let plain_len = sealed_len - ENVELOPE_HEADER_LEN - TAG_LEN;
    let mut plain = vec![0u8; plain_len];
    plain[0..4].copy_from_slice(&comp_len_u32.to_le_bytes());
    plain[4..4 + compressed.len()].copy_from_slice(&compressed);
    // Remaining bytes in `plain[4 + compressed.len()..]` are 0x00 zero-padding.

    let aad = header.encode();
    let ct_and_tag = crypto::aead_encrypt(sync_key, &header.nonce, &plain, &aad)?;
    debug_assert_eq!(ct_and_tag.len(), plain_len + TAG_LEN);

    let mut bytes = Vec::with_capacity(sealed_len);
    bytes.extend_from_slice(&aad);
    bytes.extend_from_slice(&ct_and_tag);
    debug_assert_eq!(bytes.len(), sealed_len);

    let mut tag = [0u8; TAG_LEN];
    tag.copy_from_slice(&bytes[bytes.len() - TAG_LEN..]);

    Ok(SealedEnvelope {
        header: header.clone(),
        bytes,
        tag,
        uncompressed_bytes: raw.len(),
        compressed_bytes: compressed.len(),
    })
}

/// Read an envelope stream with a hard `64 MiB + 1` cap (`RB-021.3` DoS defense)
/// and validate its power-of-two size in `[4096, 64 MiB]`.
pub fn read_envelope_bounded<R: Read>(reader: R) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader
        .take(ENVELOPE_MAX_BYTES as u64 + 1)
        .read_to_end(&mut buf)?;
    validate_sealed_len(buf.len())?;
    Ok(buf)
}

fn validate_sealed_len(len: usize) -> Result<()> {
    if len > ENVELOPE_MAX_BYTES {
        return Err(MnemoError::Invalid(format!(
            "sync envelope exceeds 64 MiB maximum size (>{ENVELOPE_MAX_BYTES} bytes)"
        )));
    }
    if len < ENVELOPE_MIN_BYTES {
        return Err(MnemoError::Invalid(format!(
            "sync envelope too small ({len} bytes; minimum is {ENVELOPE_MIN_BYTES} bytes)"
        )));
    }
    if !len.is_power_of_two() {
        return Err(MnemoError::Invalid(format!(
            "sync envelope size ({len} bytes) is not a power of two in [{ENVELOPE_MIN_BYTES}, {ENVELOPE_MAX_BYTES}]"
        )));
    }
    Ok(())
}

/// Parse the cleartext header of a sealed envelope buffer without decrypting.
pub fn peek_envelope_header(buf: &[u8]) -> Result<(EnvelopeHeader, [u8; TAG_LEN])> {
    validate_sealed_len(buf.len())?;
    let header = EnvelopeHeader::parse(&buf[..ENVELOPE_HEADER_LEN])?;
    let mut tag = [0u8; TAG_LEN];
    tag.copy_from_slice(&buf[buf.len() - TAG_LEN..]);
    Ok((header, tag))
}

/// Verify and decrypt a sealed `MNSYNC1` envelope buffer (`RB-021.3`).
///
/// Order of checks:
/// 1. Sealed length is a power of two in `[4096, 64 MiB]`.
/// 2. 65-byte header parses cleanly (`MNSYNC1`, `version == 1`, `flags == 0`,
///    `key_epoch >= 1`, `seq >= 1`).
/// 3. `group_id` and `key_epoch` match expected values.
/// 4. AES-256-GCM tag verifies over `&buf[..65]` BEFORE any decompression.
/// 5. `compressed_len` bounds and all-zero `zero_pad` verify.
/// 6. Streaming `zstd::Decoder` + `Read::take(128 MiB + 1)` decompresses payload.
/// 7. Named-map MessagePack payload decodes and every record's visibility and
///    vector byte length are verified.
pub fn open_envelope_bytes(
    buf: &[u8],
    expected_group_id: &[u8; SYNC_ID_LEN],
    expected_key_epoch: u32,
    sync_key: &[u8; KEY_LEN],
) -> Result<OpenedEnvelope> {
    let (header, tag) = peek_envelope_header(buf)?;
    if header.group_id != *expected_group_id {
        return Err(MnemoError::Invalid(format!(
            "sync envelope belongs to a different sync group ({}, expected {})",
            id_hex(&header.group_id),
            id_hex(expected_group_id),
        )));
    }
    if header.key_epoch != expected_key_epoch {
        return Err(MnemoError::Invalid(format!(
            "sync envelope uses key_epoch {}, but this brain is at key_epoch {}; \
             update this replica's sync key before importing",
            header.key_epoch, expected_key_epoch,
        )));
    }
    let plain = crypto::aead_decrypt(
        sync_key,
        &header.nonce,
        &buf[ENVELOPE_HEADER_LEN..],
        &buf[..ENVELOPE_HEADER_LEN],
    )?;
    let (payload, memories) = decode_plaintext_payload(&plain)?;
    Ok(OpenedEnvelope {
        header,
        tag,
        payload,
        memories,
    })
}

/// Post-AEAD inner decode: verify `compressed_len` framing and zero-padding,
/// decompress with a streaming 128 MiB cap (`zstd::Decoder` + `Read::take`),
/// decode named-map MessagePack [`EnvelopePayload`], and validate every record.
pub(crate) fn decode_plaintext_payload(plain: &[u8]) -> Result<(EnvelopePayload, Vec<Memory>)> {
    if plain.len() < 4 {
        return Err(MnemoError::Invalid(
            "sync envelope plaintext shorter than 4-byte length prefix".into(),
        ));
    }
    let compressed_len = u32::from_le_bytes([plain[0], plain[1], plain[2], plain[3]]) as usize;
    let end = 4usize
        .checked_add(compressed_len)
        .ok_or_else(|| MnemoError::Invalid("sync envelope compressed_len overflow".into()))?;
    if end > plain.len() {
        return Err(MnemoError::Invalid(format!(
            "sync envelope compressed_len ({compressed_len}) exceeds plaintext size ({})",
            plain.len() - 4
        )));
    }
    if !plain[end..].iter().all(|&b| b == 0) {
        return Err(MnemoError::Invalid(
            "sync envelope has non-zero padding bytes".into(),
        ));
    }
    let compressed = &plain[4..end];
    let mut decoder = zstd::stream::read::Decoder::new(compressed)
        .map_err(|e| MnemoError::Invalid(format!("sync envelope zstd decoder init failed: {e}")))?;
    let mut decompressed = Vec::new();
    decoder
        .by_ref()
        .take(ENVELOPE_MAX_DECOMPRESSED_BYTES as u64 + 1)
        .read_to_end(&mut decompressed)
        .map_err(|e| MnemoError::Invalid(format!("sync envelope zstd decompress failed: {e}")))?;
    if decompressed.len() > ENVELOPE_MAX_DECOMPRESSED_BYTES {
        return Err(MnemoError::Invalid(format!(
            "sync envelope decompressed payload exceeds 128 MiB limit (>{ENVELOPE_MAX_DECOMPRESSED_BYTES} bytes)"
        )));
    }
    let payload: EnvelopePayload = rmp_serde::from_slice(&decompressed)
        .map_err(|e| MnemoError::Serialize(format!("malformed sync envelope payload: {e}")))?;
    let memories = validate_and_unpack_payload(&payload)?;
    Ok((payload, memories))
}

fn validate_payload_before_seal(payload: &EnvelopePayload) -> Result<()> {
    if payload.schema_version == 0 || payload.schema_version > ENVELOPE_PAYLOAD_SCHEMA_VERSION {
        return Err(MnemoError::Invalid(format!(
            "unsupported sync envelope payload schema_version {} (this build supports 1..={ENVELOPE_PAYLOAD_SCHEMA_VERSION}); upgrade mnemo",
            payload.schema_version
        )));
    }
    if !VISIBILITY_LEVELS.contains(&payload.visibility.as_str()) {
        return Err(MnemoError::Invalid(format!(
            "sync envelope visibility {:?} must be one of {:?}",
            payload.visibility, VISIBILITY_LEVELS
        )));
    }
    let dims = payload.dimensions as usize;
    if dims == 0 || dims > MAX_ENVELOPE_DIMENSIONS {
        return Err(MnemoError::Invalid(format!(
            "sync envelope dimensions ({dims}) out of valid range 1..={MAX_ENVELOPE_DIMENSIONS}"
        )));
    }
    for k in payload.since_vector.keys() {
        if decode_hex_16(k).is_none() {
            return Err(MnemoError::Invalid(format!(
                "sync envelope since_vector key {k:?} is not 32-char lowercase hex"
            )));
        }
    }
    for rec in &payload.records {
        let vis = rec
            .metadata
            .get(crate::memory::MNEMO_META_VISIBILITY)
            .and_then(Value::as_str)
            .unwrap_or("team");
        if vis != payload.visibility {
            return Err(MnemoError::Invalid(format!(
                "sync envelope visibility isolation violation before seal: record visibility {vis:?} != {:?}",
                payload.visibility
            )));
        }
    }
    Ok(())
}

fn validate_and_unpack_payload(payload: &EnvelopePayload) -> Result<Vec<Memory>> {
    validate_payload_before_seal(payload)?;
    let dims = payload.dimensions as usize;
    if let Some(ref emb) = payload.embedder {
        if emb.dimensions != dims {
            return Err(MnemoError::Invalid(format!(
                "sync envelope embedder dimensions ({}) do not match payload dimensions ({dims})",
                emb.dimensions
            )));
        }
    }
    let mut memories = Vec::with_capacity(payload.records.len());
    for rec in &payload.records {
        let m = rec.to_memory(dims, payload.float_vectors)?;
        let vis = visibility_of(&m);
        if vis != payload.visibility {
            return Err(MnemoError::Invalid(format!(
                "sync envelope visibility isolation violation: record {} has visibility {:?}, \
                 but envelope declares {:?} (R-004.5)",
                m.id, vis, payload.visibility
            )));
        }
        memories.push(m);
    }
    Ok(memories)
}

/// Two-entry fuzz harness hooks exposed via `crate::__fuzz` (`RB-021.3`).
pub(crate) mod fuzz {
    use super::*;

    const FUZZ_GROUP_ID: [u8; SYNC_ID_LEN] = [0x42; SYNC_ID_LEN];
    const FUZZ_GROUP_KEY: [u8; KEY_LEN] = [0x24; KEY_LEN];
    const FUZZ_KEY_EPOCH: u32 = 1;

    /// Outer sealed-envelope entry point: feeds arbitrary bytes through
    /// length/power-of-two checks, 65B header parsing, and AES-256-GCM verify.
    pub(crate) fn decode_outer(bytes: &[u8]) -> Result<()> {
        let sync_key = crypto::derive_sync_key(&FUZZ_GROUP_ID, &FUZZ_GROUP_KEY, FUZZ_KEY_EPOCH);
        let _ = peek_envelope_header(bytes);
        open_envelope_bytes(bytes, &FUZZ_GROUP_ID, FUZZ_KEY_EPOCH, &sync_key).map(|_| ())
    }

    /// Inner post-AEAD entry point: feeds arbitrary bytes directly to
    /// `decode_plaintext_payload`, plus framed variants (valid `compressed_len`
    /// with zero padding, and with zstd frame magic prepended) so fuzzing
    /// reaches padding, streaming zstd decompression, MessagePack decode, and
    /// visibility/vector validation without stopping at the GCM tag.
    pub(crate) fn decode_inner(bytes: &[u8]) -> Result<()> {
        let _ = decode_plaintext_payload(bytes);

        // Variant 2: valid 4-byte LE compressed_len prefix + 16 zero pad bytes.
        if let Ok(len_u32) = u32::try_from(bytes.len()) {
            let mut framed = Vec::with_capacity(4 + bytes.len() + 16);
            framed.extend_from_slice(&len_u32.to_le_bytes());
            framed.extend_from_slice(bytes);
            framed.resize(4 + bytes.len() + 16, 0);
            let _ = decode_plaintext_payload(&framed);
        }

        // Variant 3: prepend zstd magic so arbitrary bytes hit zstd frame parsing.
        if let Ok(len_u32) = u32::try_from(bytes.len().saturating_add(4)) {
            let mut zframed = Vec::with_capacity(8 + bytes.len());
            zframed.extend_from_slice(&len_u32.to_le_bytes());
            zframed.extend_from_slice(&[0x28, 0xB5, 0x2F, 0xFD]);
            zframed.extend_from_slice(bytes);
            let _ = decode_plaintext_payload(&zframed);
        }

        // Variant 4: compress arbitrary bytes as valid zstd so fuzzing directly
        // exercises rmp_serde EnvelopePayload decoding and validation.
        if bytes.len() <= 1 << 20 {
            if let Ok(comp) = zstd::stream::encode_all(bytes, 1) {
                if let Ok(len_u32) = u32::try_from(comp.len()) {
                    let mut mframed = Vec::with_capacity(4 + comp.len());
                    mframed.extend_from_slice(&len_u32.to_le_bytes());
                    mframed.extend_from_slice(&comp);
                    let _ = decode_plaintext_payload(&mframed);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::MNEMO_META_VISIBILITY;

    fn sample_header(seq: u64) -> EnvelopeHeader {
        EnvelopeHeader {
            version: ENVELOPE_VERSION,
            flags: ENVELOPE_FLAGS_V1,
            group_id: [0x11; 16],
            key_epoch: 1,
            replica_id: [0x22; 16],
            seq,
            nonce: [0x33; 12],
        }
    }

    fn sample_memory(vis: &str, dims: usize) -> Memory {
        let mut m = Memory::new(
            "hello sync envelope",
            MemoryType::Semantic,
            vec![0.25f32; dims],
        );
        if vis != "team" {
            m.metadata
                .insert(MNEMO_META_VISIBILITY.into(), Value::String(vis.into()));
        }
        m
    }

    #[test]
    fn seal_and_open_roundtrip_f16_and_f32() {
        let group_key = [0x99u8; 32];
        let hdr = sample_header(1);
        let sync_key = crypto::derive_sync_key(&hdr.group_id, &group_key, hdr.key_epoch);

        for float_vectors in [false, true] {
            let mem = sample_memory("private", 8);
            let rec = EnvelopeRecord::from_memory(&mem, 8, float_vectors).unwrap();
            assert_eq!(rec.vector_bytes.len(), if float_vectors { 32 } else { 16 });
            let payload = EnvelopePayload {
                schema_version: 1,
                visibility: "private".into(),
                dimensions: 8,
                embedder: Some(EnvelopeEmbedder {
                    name: "test-embed".into(),
                    dimensions: 8,
                    normalize: true,
                    query_convention: String::new(),
                }),
                float_vectors,
                device_label: Some("laptop-a".into()),
                since_vector: BTreeMap::from([(id_hex(&[0xaa; 16]), 3)]),
                records: vec![rec],
            };
            let sealed = seal_envelope(&hdr, &payload, &sync_key).unwrap();
            assert_eq!(sealed.bytes.len(), ENVELOPE_MIN_BYTES);
            assert!(sealed.bytes.len().is_power_of_two());

            let opened = open_envelope_bytes(&sealed.bytes, &hdr.group_id, 1, &sync_key).unwrap();
            assert_eq!(opened.header, hdr);
            assert_eq!(opened.tag, sealed.tag);
            assert_eq!(opened.payload.visibility, "private");
            assert_eq!(opened.payload.float_vectors, float_vectors);
            assert_eq!(opened.memories.len(), 1);
            assert_eq!(opened.memories[0].id, mem.id);
            assert_eq!(opened.memories[0].content, "hello sync envelope");
            assert_eq!(opened.memories[0].vector, vec![0.25f32; 8]);
        }
    }

    #[test]
    fn rejects_header_tamper_flags_seq_zero_and_bad_padding() {
        let group_key = [0x99u8; 32];
        let hdr = sample_header(1);
        let sync_key = crypto::derive_sync_key(&hdr.group_id, &group_key, 1);
        let mem = sample_memory("team", 4);
        let payload = EnvelopePayload {
            schema_version: 1,
            visibility: "team".into(),
            dimensions: 4,
            embedder: None,
            float_vectors: false,
            device_label: None,
            since_vector: BTreeMap::new(),
            records: vec![EnvelopeRecord::from_memory(&mem, 4, false).unwrap()],
        };
        let sealed = seal_envelope(&hdr, &payload, &sync_key).unwrap();

        // Non-zero flags rejected in header parse.
        let mut bad_flags = sealed.bytes.clone();
        bad_flags[8] = 1;
        assert!(open_envelope_bytes(&bad_flags, &hdr.group_id, 1, &sync_key).is_err());

        // seq == 0 rejected.
        let mut bad_seq = sealed.bytes.clone();
        bad_seq[45..53].fill(0);
        assert!(open_envelope_bytes(&bad_seq, &hdr.group_id, 1, &sync_key).is_err());

        // Tampered AAD (seq changed from 1 to 2) fails GCM authentication.
        let mut tampered_aad = sealed.bytes.clone();
        tampered_aad[45..53].copy_from_slice(&2u64.to_le_bytes());
        assert!(open_envelope_bytes(&tampered_aad, &hdr.group_id, 1, &sync_key).is_err());

        // Non-power-of-two length rejected.
        let mut non_pow2 = sealed.bytes.clone();
        non_pow2.push(0);
        assert!(open_envelope_bytes(&non_pow2, &hdr.group_id, 1, &sync_key).is_err());

        // Non-zero padding byte rejected after decrypt.
        let comp =
            zstd::stream::encode_all(&rmp_serde::to_vec_named(&payload).unwrap()[..], 1).unwrap();
        let mut plain = vec![0u8; 4 + comp.len() + 16];
        plain[0..4].copy_from_slice(&(comp.len() as u32).to_le_bytes());
        plain[4..4 + comp.len()].copy_from_slice(&comp);
        *plain.last_mut().unwrap() = 0x01;
        let err = decode_plaintext_payload(&plain).unwrap_err();
        assert!(err.to_string().contains("non-zero padding"), "{err}");
    }

    #[test]
    fn rejects_zstd_bomb_over_128_mib() {
        // Compress 130 MiB of zeros into a few KiB zstd frame.
        let mut enc = zstd::stream::write::Encoder::new(Vec::new(), 1).unwrap();
        let chunk = vec![0u8; 1024 * 1024];
        for _ in 0..130 {
            std::io::Write::write_all(&mut enc, &chunk).unwrap();
        }
        let comp = enc.finish().unwrap();
        assert!(
            comp.len() < 100_000,
            "zstd bomb should be tiny: {}",
            comp.len()
        );

        let mut plain = Vec::with_capacity(4 + comp.len());
        plain.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        plain.extend_from_slice(&comp);
        let err = decode_plaintext_payload(&plain).unwrap_err();
        assert!(err.to_string().contains("128 MiB"), "{err}");
    }

    #[test]
    fn rejects_visibility_mismatch_inside_ciphertext() {
        let group_key = [0x99u8; 32];
        let hdr = sample_header(1);
        let sync_key = crypto::derive_sync_key(&hdr.group_id, &group_key, 1);
        let private_mem = sample_memory("private", 4);
        let bad_payload = EnvelopePayload {
            schema_version: 1,
            visibility: "team".into(), // declares team, contains private record!
            dimensions: 4,
            embedder: None,
            float_vectors: false,
            device_label: None,
            since_vector: BTreeMap::new(),
            records: vec![EnvelopeRecord::from_memory(&private_mem, 4, false).unwrap()],
        };
        // Seal itself refuses mixed visibility.
        assert!(seal_envelope(&hdr, &bad_payload, &sync_key).is_err());

        // Even if a hostile peer hand-crafts and encrypts a mixed-visibility
        // envelope, open_envelope_bytes rejects it after AEAD verify.
        let raw = rmp_serde::to_vec_named(&bad_payload).unwrap();
        let comp = zstd::stream::encode_all(&raw[..], 1).unwrap();
        let mut plain = vec![0u8; ENVELOPE_MIN_BYTES - ENVELOPE_HEADER_LEN - TAG_LEN];
        plain[0..4].copy_from_slice(&(comp.len() as u32).to_le_bytes());
        plain[4..4 + comp.len()].copy_from_slice(&comp);
        let aad = hdr.encode();
        let ct = crypto::aead_encrypt(&sync_key, &hdr.nonce, &plain, &aad).unwrap();
        let mut bytes = Vec::with_capacity(ENVELOPE_MIN_BYTES);
        bytes.extend_from_slice(&aad);
        bytes.extend_from_slice(&ct);

        let err = open_envelope_bytes(&bytes, &hdr.group_id, 1, &sync_key).unwrap_err();
        assert!(err.to_string().contains("visibility isolation"), "{err}");
    }

    #[test]
    fn read_envelope_bounded_rejects_over_64_mib() {
        // Virtual reader yielding 64 MiB + 1 zero bytes without allocating 64 MiB up front.
        let reader = std::io::repeat(0u8).take(ENVELOPE_MAX_BYTES as u64 + 1024);
        let err = read_envelope_bounded(reader).unwrap_err();
        assert!(err.to_string().contains("64 MiB"), "{err}");
    }
}
