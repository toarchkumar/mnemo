//! Fuzz target: `MNSYNC1` sync change-set envelope (v0.22.0, `RB-021.3`).
//!
//! Two entry points share one corpus:
//! 1. **Outer sealed envelope** (`decode_sync_envelope_outer`): exercises
//!    power-of-two size checks, 65-byte header parsing (`flags == 0`,
//!    `seq >= 1`, `key_epoch >= 1`), and AES-256-GCM authentication.
//! 2. **Inner post-AEAD payload** (`decode_sync_envelope_inner`): bypasses the
//!    GCM tag so fuzzing directly reaches `compressed_len`, zero-padding
//!    checks, streaming zstd decompression (128 MiB DoS cap), named-map
//!    MessagePack `EnvelopePayload` decoding, and per-record visibility +
//!    vector validation.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = mnemo_engine::__fuzz::decode_sync_envelope_outer(data);
    let _ = mnemo_engine::__fuzz::decode_sync_envelope_inner(data);
});
