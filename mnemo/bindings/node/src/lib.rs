//! Node.js / TypeScript NAPI-RS v3 bindings for `mnemo-engine` — the encrypted,
//! single-file, portable agent-memory engine.
//!
//! Architecture invariants (`spec.v0270`, `REV-033.2`, `REV-033.4`):
//! - Targets N-API >= 8 (Node >= 20 LTS, Bun, Deno).
//! - Zero `tokio_rt` / Tokio dependency: every blocking/I/O method schedules on
//!   libuv's built-in worker thread pool via `napi::Task` + `AsyncTask`.
//! - Handle concurrency safety: `Mnemo` and `BrainSet` wrap internal handles in
//!   `Arc<Mutex<Option<...>>>` so concurrent `Promise.all` calls serialize safely
//!   and `close()` / `closeSync()` release file locks idempotently.
//! - Zeroized secrets: passphrases (`Zeroizing<String>`) and 32-byte keys
//!   (`Zeroizing<[u8; 32]>`) are scrubbed on drop and never echoed in JS errors.
//! - Zero-copy vector input for `Float32Array` (and `number[]` fallback).

mod brain_set;
mod embedder;
mod error;
mod handle;
mod mnemo_class;
mod types;

use mnemo_engine::Mnemo;
use napi::bindgen_prelude::*;
use napi_derive::napi;

pub use brain_set::JsBrainSet;
pub use mnemo_class::JsMnemo;
pub use types::*;

use crate::error::{to_napi, AsyncWork};

/// Report this build's engine version, target triple, and hardware AES/PMULL
/// crypto backend configuration.
#[napi]
pub fn build_info() -> BuildInfoObj {
    let bi = mnemo_engine::build_info();
    BuildInfoObj {
        version: bi.version.to_string(),
        target: bi.target.to_string(),
        aes_backend: bi.aes_backend.to_string(),
        polyval_backend: bi.polyval_backend.to_string(),
    }
}

/// Generate a cryptographically random 32-byte raw encryption key (`Buffer`).
#[napi]
pub fn generate_key() -> Buffer {
    let key = mnemo_engine::Mnemo::generate_key();
    Buffer::from(key.as_slice())
}

/// Inspect the built-in Candle embedder's availability and local cache status.
#[napi]
pub fn builtin_embedder_info() -> BuiltinEmbedderInfoObj {
    #[cfg(feature = "embed-candle")]
    {
        let id = mnemo_engine::builtin::identity();
        let cache_dir = mnemo_engine::builtin::cache_dir()
            .ok()
            .map(|p| p.display().to_string());
        BuiltinEmbedderInfoObj {
            available: true,
            installed: mnemo_engine::builtin::is_installed(),
            name: Some(id.name),
            dimensions: Some(id.dimensions as u32),
            cache_dir,
        }
    }
    #[cfg(not(feature = "embed-candle"))]
    {
        BuiltinEmbedderInfoObj {
            available: false,
            installed: false,
            name: None,
            dimensions: None,
            cache_dir: None,
        }
    }
}

/// Download and verify the built-in Candle embedder model files asynchronously
/// on libuv's thread pool (returns the local model cache directory path).
#[napi]
pub fn install_builtin_embedder() -> AsyncTask<AsyncWork<String>> {
    AsyncWork::spawn(move || {
        #[cfg(feature = "embed-candle")]
        {
            let path = mnemo_engine::builtin::install(&mut |_| {}).map_err(to_napi)?;
            Ok(path.display().to_string())
        }
        #[cfg(not(feature = "embed-candle"))]
        {
            Err(to_napi(mnemo_engine::MnemoError::Unsupported(
                "built-in embedder is not compiled in this build (missing 'embed-candle' feature)"
                    .into(),
            )))
        }
    })
}

/// Compact a closed `.mnemo` file on disk (reclaiming deleted records and
/// converting older v4–v8 files to v9) asynchronously on libuv.
#[napi]
pub fn compact_file(
    path: String,
    passphrase_or_key: Either<String, Uint8Array>,
) -> Result<AsyncTask<AsyncWork<CompactReportObj>>> {
    let secret = match passphrase_or_key {
        Either::A(pp) => SecretMaterial::from_passphrase(pp),
        Either::B(k) => SecretMaterial::from_key_bytes(k.as_ref())?,
    };
    Ok(AsyncWork::spawn(move || {
        let report = match &secret {
            SecretMaterial::Passphrase(pp) => Mnemo::compact_file(&path, pp.as_str()),
            SecretMaterial::Key(k) => Mnemo::compact_file_with_key(&path, k),
        }
        .map_err(to_napi)?;
        Ok(report.into())
    }))
}
