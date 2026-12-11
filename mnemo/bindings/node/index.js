'use strict';

const fs = require('node:fs');
const path = require('node:path');

// =========================================================================
// Typed Error Hierarchy (mirrors mnemo_engine::MnemoError)
// =========================================================================

class MnemoError extends Error {
  constructor(message, code = 'MNEMO_ERROR', cause) {
    super(message, cause ? { cause } : undefined);
    this.name = this.constructor.name;
    this.code = code;
    if (Error.captureStackTrace) {
      Error.captureStackTrace(this, this.constructor);
    }
  }
}

class FormatTooOldError extends MnemoError {}
class UnsupportedVersionError extends MnemoError {}
class EmbedderMismatchError extends MnemoError {}
class WrongPassphraseError extends MnemoError {}
class LockedError extends MnemoError {}
class ReadOnlyError extends MnemoError {}
class NeedsWriteOpenError extends MnemoError {}
class CorruptError extends MnemoError {}
class NotAMnemoFileError extends MnemoError {}
class NotFoundError extends MnemoError {}
class DimensionMismatchError extends MnemoError {}
class InvalidArgumentError extends MnemoError {}
class ClosedError extends MnemoError {}
class CancelledError extends MnemoError {}
class UnsupportedError extends MnemoError {}
class MaybeStoredError extends MnemoError {}
class ReplacedError extends MnemoError {}
class ReplacedDuringWriteError extends MnemoError {}

const ERROR_CLASSES = {
  MNEMO_FORMAT_TOO_OLD: FormatTooOldError,
  MNEMO_UNSUPPORTED_VERSION: UnsupportedVersionError,
  MNEMO_EMBEDDER_MISMATCH: EmbedderMismatchError,
  MNEMO_WRONG_PASSPHRASE: WrongPassphraseError,
  MNEMO_LOCKED: LockedError,
  MNEMO_READ_ONLY: ReadOnlyError,
  MNEMO_NEEDS_WRITE_OPEN: NeedsWriteOpenError,
  MNEMO_CORRUPT: CorruptError,
  MNEMO_NOT_A_MNEMO_FILE: NotAMnemoFileError,
  MNEMO_NOT_FOUND: NotFoundError,
  MNEMO_DIMENSION_MISMATCH: DimensionMismatchError,
  MNEMO_INVALID_ARGUMENT: InvalidArgumentError,
  MNEMO_CLOSED: ClosedError,
  MNEMO_CANCELLED: CancelledError,
  MNEMO_UNSUPPORTED: UnsupportedError,
  MNEMO_MAYBE_STORED: MaybeStoredError,
  MNEMO_REPLACED: ReplacedError,
  MNEMO_REPLACED_DURING_WRITE: ReplacedDuringWriteError,
  MNEMO_ERROR: MnemoError,
};

const TAG_RE = /^\[(MNEMO_[A-Z0-9_]+)\]\s*(.*)$/s;

function toTypedError(err) {
  if (err instanceof MnemoError) {
    return err;
  }
  const msg = err && typeof err.message === 'string' ? err.message : String(err);
  const match = TAG_RE.exec(msg);
  if (match) {
    const code = match[1];
    const cleanMessage = match[2] || msg;
    const Cls = ERROR_CLASSES[code] || MnemoError;
    return new Cls(cleanMessage, code, err);
  }
  return err;
}

function wrapCallable(fn) {
  return function wrappedMnemoCall(...args) {
    try {
      const out = fn.apply(this, args);
      if (out && typeof out.then === 'function') {
        return out.catch((err) => {
          throw toTypedError(err);
        });
      }
      return out;
    } catch (err) {
      throw toTypedError(err);
    }
  };
}

function wrapClassMethods(Cls, staticNames, protoNames) {
  for (const name of staticNames) {
    if (typeof Cls[name] === 'function') {
      Cls[name] = wrapCallable(Cls[name]);
    }
  }
  for (const name of protoNames) {
    if (typeof Cls.prototype[name] === 'function') {
      Cls.prototype[name] = wrapCallable(Cls.prototype[name]);
    }
  }
}

// =========================================================================
// Native Addon Platform Loader (REV-033.1, REV-033.2)
// =========================================================================

const SUPPORTED_TARGETS = [
  'darwin-arm64',
  'darwin-x64',
  'linux-x64-gnu',
  'linux-arm64-gnu',
  'win32-x64-msvc',
];

function isMuslLinux() {
  if (process.platform !== 'linux') {
    return false;
  }
  try {
    if (process.report && typeof process.report.getReport === 'function') {
      const report = process.report.getReport();
      const header = report && report.header;
      if (header && header.glibcVersionRuntime) {
        return false;
      }
      if (report && Array.isArray(report.sharedObjects)) {
        if (report.sharedObjects.some((so) => /libc\.musl|ld-musl/i.test(so))) {
          return true;
        }
      }
    }
  } catch {
    // Fall through to filesystem probe.
  }
  try {
    if (fs.existsSync('/etc/alpine-release')) {
      return true;
    }
  } catch {
    // Ignore probe errors.
  }
  return false;
}

function detectPlatformTarget() {
  const { platform, arch } = process;

  if (platform === 'darwin') {
    if (arch === 'arm64') return { target: 'darwin-arm64', pkg: '@emnemo/mnemo-engine-darwin-arm64' };
    if (arch === 'x64') return { target: 'darwin-x64', pkg: '@emnemo/mnemo-engine-darwin-x64' };
  }

  if (platform === 'linux') {
    if (isMuslLinux()) {
      return { target: `linux-${arch}-musl`, pkg: null, musl: true };
    }
    if (arch === 'x64') return { target: 'linux-x64-gnu', pkg: '@emnemo/mnemo-engine-linux-x64-gnu' };
    if (arch === 'arm64') return { target: 'linux-arm64-gnu', pkg: '@emnemo/mnemo-engine-linux-arm64-gnu' };
  }

  if (platform === 'win32') {
    if (arch === 'x64') return { target: 'win32-x64-msvc', pkg: '@emnemo/mnemo-engine-win32-x64-msvc' };
  }

  return { target: `${platform}-${arch}`, pkg: null, musl: false };
}

function formatUnsupportedPlatformError(info) {
  const supported = SUPPORTED_TARGETS.join(', ');
  if (info.musl) {
    return new UnsupportedError(
      `mnemo-engine does not ship prebuilt Alpine/musl (${info.target}) binaries. ` +
        `Use a glibc-based Linux image (e.g. node:22-slim on Debian/Ubuntu with glibc >= 2.35), ` +
        `or build the native addon from source with Rust (cargo build --release --manifest-path mnemo/bindings/node/Cargo.toml). ` +
        `Supported prebuilt targets: ${supported}.`,
      'MNEMO_UNSUPPORTED'
    );
  }
  return new UnsupportedError(
    `mnemo-engine does not ship a prebuilt native binary for platform '${info.target}'. ` +
      `Supported prebuilt targets: ${supported}. ` +
      `You can build from source with Rust (cargo build --release --manifest-path mnemo/bindings/node/Cargo.toml) ` +
      `and point MNEMO_NATIVE_PATH to the compiled .node file.`,
    'MNEMO_UNSUPPORTED'
  );
}

function loadNativeBinding() {
  const errors = [];

  // 1. Explicit developer / CI override.
  if (process.env.MNEMO_NATIVE_PATH) {
    return require(path.resolve(process.env.MNEMO_NATIVE_PATH));
  }

  const info = detectPlatformTarget();

  // 2. Local dev / CI compiled addon alongside index.js.
  const localCandidates = [
    path.join(__dirname, `mnemo-engine.${info.target}.node`),
    path.join(__dirname, 'mnemo_node.node'),
  ];
  for (const candidate of localCandidates) {
    if (fs.existsSync(candidate)) {
      return require(candidate);
    }
  }

  // 3. Unsupported platform (e.g. Alpine musl, win32-arm64, FreeBSD).
  if (!info.pkg) {
    throw formatUnsupportedPlatformError(info);
  }

  // 4. Published scoped platform package (`@emnemo/mnemo-engine-<target>`).
  try {
    return require(info.pkg);
  } catch (err) {
    errors.push(err);
  }

  const detail = errors.map((e) => (e && e.message) || String(e)).join('; ');
  throw new Error(
    `Failed to load native mnemo-engine binding for '${info.target}' (package '${info.pkg}'). ` +
      `Ensure optionalDependencies were installed (avoid --omit=optional), check glibc >= 2.35 on Linux, ` +
      `or build from source and set MNEMO_NATIVE_PATH. Underlying error: ${detail}`
  );
}

// =========================================================================
// Wire Native Binding, Typed Errors, and Explicit Resource Management
// =========================================================================

const native = loadNativeBinding();

const Mnemo = native.Mnemo;
const NativeBrainSet = native.BrainSet;

wrapClassMethods(
  Mnemo,
  ['create', 'open', 'openWithKeychain', 'openShared', 'openSync'],
  [
    'useBuiltinEmbedder',
    'setEmbedder',
    'remember',
    'rememberText',
    'rememberKeyed',
    'update',
    'get',
    'delete',
    'forget',
    'history',
    'recall',
    'recallBudgeted',
    'recallText',
    'recallTextBudgeted',
    'flush',
    'len',
    'stats',
    'about',
    'verify',
    'compact',
    'snapshots',
    'restore',
    'restoreTo',
    'confirm',
    'why',
    'brief',
    'threadAppend',
    'threadList',
    'threadSearch',
    'threadRead',
    'essenceRender',
    'essenceAdd',
    'essenceUpdate',
    'essenceResolve',
    'cachePut',
    'cacheGet',
    'cachePutSemantic',
    'cacheGetSemantic',
    'cacheStats',
    'close',
    'closeSync',
    'recallSync',
    'getSync',
    'cacheGetSync',
  ]
);

wrapClassMethods(
  NativeBrainSet,
  ['open'],
  [
    'useBuiltinEmbedder',
    'setEmbedder',
    'attach',
    'recall',
    'recallText',
    'rememberText',
    'why',
    'status',
    'close',
    'closeSync',
  ]
);

// Proxy BrainSet constructor so `new BrainSet(...)` errors are also typed
// while keeping `await BrainSet.open(...) instanceof BrainSet === true`.
const BrainSet = new Proxy(NativeBrainSet, {
  construct(target, args, newTarget) {
    try {
      return Reflect.construct(target, args, newTarget);
    } catch (err) {
      throw toTypedError(err);
    }
  },
});

// Explicit Resource Management (`await using` and `using`, Node >= 20).
if (typeof Symbol.asyncDispose === 'symbol') {
  Mnemo.prototype[Symbol.asyncDispose] = function asyncDispose() {
    return this.close();
  };
  NativeBrainSet.prototype[Symbol.asyncDispose] = function asyncDispose() {
    return this.close();
  };
}

if (typeof Symbol.dispose === 'symbol') {
  Mnemo.prototype[Symbol.dispose] = function dispose() {
    this.closeSync();
  };
  NativeBrainSet.prototype[Symbol.dispose] = function dispose() {
    this.closeSync();
  };
}

const buildInfo = wrapCallable(native.buildInfo);
const generateKey = wrapCallable(native.generateKey);
const builtinEmbedderInfo = wrapCallable(native.builtinEmbedderInfo);
const installBuiltinEmbedder = wrapCallable(native.installBuiltinEmbedder);
const compactFile = wrapCallable(native.compactFile);

module.exports = {
  Mnemo,
  // Preview-binding compatibility alias.
  Database: Mnemo,
  BrainSet,
  buildInfo,
  generateKey,
  builtinEmbedderInfo,
  installBuiltinEmbedder,
  compactFile,
  // Typed Error classes
  MnemoError,
  FormatTooOldError,
  UnsupportedVersionError,
  EmbedderMismatchError,
  WrongPassphraseError,
  LockedError,
  ReadOnlyError,
  NeedsWriteOpenError,
  CorruptError,
  NotAMnemoFileError,
  NotFoundError,
  DimensionMismatchError,
  InvalidArgumentError,
  ClosedError,
  CancelledError,
  UnsupportedError,
  MaybeStoredError,
  ReplacedError,
  ReplacedDuringWriteError,
  // Loader diagnostics helper (for testing & platform checks)
  _detectPlatformTarget: detectPlatformTarget,
  _formatUnsupportedPlatformError: formatUnsupportedPlatformError,
};
