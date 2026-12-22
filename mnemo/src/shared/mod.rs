//! 12.4 shared access, the lock layer (v0.14.0 step 2a). The design is in
//! `docs/design/12.4-shared-access.md`: "The protocol", "Writer
//! preference", "Long operations", "Sidecar files" and "Things (A)
//! refuses". `Mnemo::open_shared` builds on it in step 2b.

// Until step 2b's `open_shared` calls it, only the tests (and the
// `failpoints` test hooks) reach this module.
#![cfg_attr(not(any(test, feature = "failpoints")), allow(dead_code))]

mod call;
mod fscheck;
mod lock;
mod presence;
mod sidecar;

#[allow(unused_imports)]
pub(crate) use call::Call;
pub use call::CancelToken;
pub(crate) use fscheck::classify_synced_for_user;
pub use lock::{try_acquire_move_lock, MoveLockGuard, SharedOptions};
#[allow(unused_imports)]
pub(crate) use lock::{BrainLocks, Held, LockKind, WINDOWS_OLD_RENAME};
pub(crate) use presence::{
    probe as probe_presence, probe_once as probe_presence_once, PresenceLock,
};
pub use sidecar::notes as sidecar_notes;
pub(crate) use sidecar::{pid_alive, sidecar_path};

/// Test hooks: not a stable API.
#[cfg(any(test, feature = "failpoints"))]
pub(crate) mod testing {
    pub(crate) use super::fscheck::{classify_synced, linux_fs_allowed};
    pub(crate) use super::lock::VALVE_AFTER;
    pub(crate) use super::sidecar::{sidecar_path, INTENT, LOCK_INFO, SUFFIX, VALVE};
}
