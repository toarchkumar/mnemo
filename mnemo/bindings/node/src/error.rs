//! Structured error translation and tokio-free libuv `AsyncTask` runner.
//!
//! Every [`mnemo_engine::MnemoError`] is tagged with a stable `[MNEMO_<CODE>]`
//! prefix so the JavaScript wrapper can construct typed `Error` subclasses
//! (`ReadOnlyError`, `WrongPassphraseError`, `LockedError`, `ClosedError`,
//! etc.) while preserving `err instanceof Error`. Passphrases and raw 32-byte
//! keys are never formatted into any error message.

use napi::bindgen_prelude::*;
use napi::{Env, Error, Result, Status, Task};

/// Translate a core [`mnemo_engine::MnemoError`] into a tagged NAPI [`Error`].
pub fn to_napi(e: mnemo_engine::MnemoError) -> Error {
    use mnemo_engine::MnemoError as E;
    let code = match &e {
        E::FormatTooOld { .. } => "MNEMO_FORMAT_TOO_OLD",
        E::UnsupportedVersion(_) => "MNEMO_UNSUPPORTED_VERSION",
        E::EmbedderMismatch { .. } => "MNEMO_EMBEDDER_MISMATCH",
        E::WrongPassphrase => "MNEMO_WRONG_PASSPHRASE",
        E::Locked { .. } => "MNEMO_LOCKED",
        E::ReadOnly | E::ReadOnlyAttachment { .. } => "MNEMO_READ_ONLY",
        E::NeedsWriteOpen { .. } => "MNEMO_NEEDS_WRITE_OPEN",
        E::PageAuthFailed(_) | E::HeaderChecksum | E::HeaderTampered => "MNEMO_CORRUPT",
        E::BadMagic => "MNEMO_NOT_A_MNEMO_FILE",
        E::NotFound(_) => "MNEMO_NOT_FOUND",
        E::DimensionMismatch { .. } => "MNEMO_DIMENSION_MISMATCH",
        E::Invalid(_) | E::PinnedOverflow { .. } => "MNEMO_INVALID_ARGUMENT",
        E::Cancelled => "MNEMO_CANCELLED",
        E::Unsupported(_) => "MNEMO_UNSUPPORTED",
        E::MaybeStored(_) => "MNEMO_MAYBE_STORED",
        E::ReplacedDuringWrite { .. } => "MNEMO_REPLACED_DURING_WRITE",
        E::Replaced { .. } => "MNEMO_REPLACED",
        _ => "MNEMO_ERROR",
    };
    let status = match &e {
        E::Invalid(_) | E::PinnedOverflow { .. } | E::DimensionMismatch { .. } => {
            Status::InvalidArg
        }
        _ => Status::GenericFailure,
    };
    Error::new(status, format!("[{code}] {e}"))
}

/// Error returned when a method is invoked after `close()` or disposal.
pub fn closed_err(kind: &str) -> Error {
    Error::new(
        Status::GenericFailure,
        format!("[MNEMO_CLOSED] {kind} is closed"),
    )
}

/// Validation / argument error with a stable `[MNEMO_INVALID_ARGUMENT]` tag.
pub fn invalid_err(msg: impl std::fmt::Display) -> Error {
    Error::new(
        Status::InvalidArg,
        format!("[MNEMO_INVALID_ARGUMENT] {msg}"),
    )
}

/// Read-only error with a stable `[MNEMO_READ_ONLY]` tag.
pub fn read_only_err(msg: impl std::fmt::Display) -> Error {
    Error::new(Status::GenericFailure, format!("[MNEMO_READ_ONLY] {msg}"))
}

/// Internal lock-poisoning error.
pub fn poisoned_err() -> Error {
    Error::new(
        Status::GenericFailure,
        "[MNEMO_ERROR] internal handle mutex poisoned",
    )
}

/// Generic libuv thread-pool task (`napi::Task`) — runs blocking Rust/I/O work
/// off the Node.js event loop without pulling Tokio.
pub struct AsyncWork<T> {
    work: Option<Box<dyn FnOnce() -> Result<T> + Send>>,
}

impl<T> AsyncWork<T>
where
    T: Send + ToNapiValue + TypeName + 'static,
{
    /// Wrap a `Send` closure into an [`AsyncTask`] scheduled on libuv's worker pool.
    pub fn spawn<F>(f: F) -> AsyncTask<Self>
    where
        F: FnOnce() -> Result<T> + Send + 'static,
    {
        AsyncTask::new(Self {
            work: Some(Box::new(f)),
        })
    }
}

impl<T> Task for AsyncWork<T>
where
    T: Send + ToNapiValue + TypeName + 'static,
{
    type Output = T;
    type JsValue = T;

    fn compute(&mut self) -> Result<Self::Output> {
        let f = self
            .work
            .take()
            .ok_or_else(|| Error::from_reason("[MNEMO_ERROR] async task already consumed"))?;
        f()
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}
