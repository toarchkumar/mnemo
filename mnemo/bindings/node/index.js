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

function unwrapNative(resultPromiseOrValue, wrapInstance) {
  if (resultPromiseOrValue && typeof resultPromiseOrValue.then === 'function') {
    return resultPromiseOrValue.then(
      (val) => (wrapInstance ? wrapInstance(val) : val),
      (err) => {
        throw toTypedError(err);
      }
    );
  }
  return wrapInstance ? wrapInstance(resultPromiseOrValue) : resultPromiseOrValue;
}

function wrapCallable(fn) {
  return function wrappedMnemoCall(...args) {
    try {
      return unwrapNative(fn.apply(this, args));
    } catch (err) {
      throw toTypedError(err);
    }
  };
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

const NativeMnemo = native.Mnemo;
const NativeBrainSet = native.BrainSet;
const INTERNAL = Symbol('mnemo.internal');

const MNEMO_METHODS = [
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
  'memories',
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
  'renderWiki',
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
  'commitDeltas',
  'pinned',
  'policy',
  'close',
  'closeSync',
  'recallSync',
  'getSync',
  'cacheGetSync',
];

const BRAIN_SET_METHODS = [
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
];

// RB-027.2: Module-level concurrency=1 JS promise gate for handles registered
// with a custom JS embedder. Serializing on the JS event loop BEFORE entering
// native `AsyncTask` ensures at most 1 libuv worker thread ever blocks on
// `JsEmbedder::invoke`, leaving >=3 libuv worker threads free for async I/O
// (`fs.promises`, DNS, `fetch`) under default `UV_THREADPOOL_SIZE=4`.
let jsEmbedderTail = Promise.resolve();

function runWithJsEmbedderGate(fn) {
  const run = () => {
    try {
      return Promise.resolve(fn());
    } catch (err) {
      return Promise.reject(err);
    }
  };
  const next = jsEmbedderTail.then(run, run);
  jsEmbedderTail = next.then(
    () => {},
    () => {}
  );
  return next;
}

const JS_EMBEDDER_GATED_MNEMO_METHODS = new Set([
  'rememberText',
  'rememberKeyed',
  'update',
  'recallText',
  'recallTextBudgeted',
  'why',
  'cachePutSemantic',
  'cacheGetSemantic',
  'threadSearch',
  'essenceAdd',
  'commitDeltas',
]);

const JS_EMBEDDER_GATED_BRAIN_SET_METHODS = new Set([
  'recallText',
  'rememberText',
  'why',
]);

function normalizeBrainSetOpts(passphraseOrOpts) {
  if (typeof passphraseOrOpts === 'string') {
    return { passphrase: passphraseOrOpts };
  }
  return passphraseOrOpts;
}

class Mnemo {
  #inner;
  #hasJsEmbedder = false;

  constructor(token, inner) {
    if (token !== INTERNAL || !inner) {
      throw new TypeError(
        'Mnemo cannot be constructed directly; use Mnemo.open(), Mnemo.create(), Mnemo.openWithKeychain(), Mnemo.openShared(), or Mnemo.openSync()'
      );
    }
    this.#inner = inner;
  }

  static create(dbPath, passphrase, opts) {
    try {
      return unwrapNative(
        NativeMnemo.create(dbPath, passphrase, opts),
        (handle) => new Mnemo(INTERNAL, handle)
      );
    } catch (err) {
      throw toTypedError(err);
    }
  }

  static open(dbPath, passphraseOrOpts) {
    try {
      return unwrapNative(
        NativeMnemo.open(dbPath, passphraseOrOpts),
        (handle) => new Mnemo(INTERNAL, handle)
      );
    } catch (err) {
      throw toTypedError(err);
    }
  }

  static openWithKeychain(dbPath, opts) {
    try {
      return unwrapNative(
        NativeMnemo.openWithKeychain(dbPath, opts),
        (handle) => new Mnemo(INTERNAL, handle)
      );
    } catch (err) {
      throw toTypedError(err);
    }
  }

  static openShared(dbPath, passphraseOrOpts) {
    try {
      return unwrapNative(
        NativeMnemo.openShared(dbPath, passphraseOrOpts),
        (handle) => new Mnemo(INTERNAL, handle)
      );
    } catch (err) {
      throw toTypedError(err);
    }
  }

  static openSync(dbPath, passphraseOrOpts) {
    try {
      return new Mnemo(INTERNAL, NativeMnemo.openSync(dbPath, passphraseOrOpts));
    } catch (err) {
      throw toTypedError(err);
    }
  }

  _invokeNative(method, args) {
    try {
      return unwrapNative(this.#inner[method](...args));
    } catch (err) {
      throw toTypedError(err);
    }
  }

  _nativeCall(method, args) {
    if (method === 'setEmbedder') {
      const res = this._invokeNative(method, args);
      this.#hasJsEmbedder = true;
      return res;
    }
    if (method === 'useBuiltinEmbedder') {
      const res = this._invokeNative(method, args);
      return Promise.resolve(res).then((val) => {
        this.#hasJsEmbedder = false;
        return val;
      });
    }
    if (this.#hasJsEmbedder && JS_EMBEDDER_GATED_MNEMO_METHODS.has(method)) {
      return runWithJsEmbedderGate(() => this._invokeNative(method, args));
    }
    return this._invokeNative(method, args);
  }
}

for (const name of MNEMO_METHODS) {
  Mnemo.prototype[name] = function delegatedMnemoMethod(...args) {
    return this._nativeCall(name, args);
  };
}

class BrainSet {
  #inner;
  #hasJsEmbedder = false;

  constructor(primaryPathOrToken = null, optsOrInner = undefined) {
    if (primaryPathOrToken === INTERNAL && optsOrInner) {
      this.#inner = optsOrInner;
      return;
    }
    try {
      this.#inner = new NativeBrainSet(primaryPathOrToken, normalizeBrainSetOpts(optsOrInner));
    } catch (err) {
      throw toTypedError(err);
    }
  }

  static open(primaryPath = null, passphraseOrOpts = undefined) {
    try {
      return unwrapNative(
        NativeBrainSet.open(primaryPath, normalizeBrainSetOpts(passphraseOrOpts)),
        (handle) => new BrainSet(INTERNAL, handle)
      );
    } catch (err) {
      throw toTypedError(err);
    }
  }

  _invokeNative(method, args) {
    try {
      return unwrapNative(this.#inner[method](...args));
    } catch (err) {
      throw toTypedError(err);
    }
  }

  _nativeCall(method, args) {
    if (method === 'setEmbedder') {
      const res = this._invokeNative(method, args);
      this.#hasJsEmbedder = true;
      return res;
    }
    if (method === 'useBuiltinEmbedder') {
      const res = this._invokeNative(method, args);
      return Promise.resolve(res).then((val) => {
        this.#hasJsEmbedder = false;
        return val;
      });
    }
    if (this.#hasJsEmbedder && JS_EMBEDDER_GATED_BRAIN_SET_METHODS.has(method)) {
      return runWithJsEmbedderGate(() => this._invokeNative(method, args));
    }
    return this._invokeNative(method, args);
  }
}

for (const name of BRAIN_SET_METHODS) {
  BrainSet.prototype[name] = function delegatedBrainSetMethod(...args) {
    return this._nativeCall(name, args);
  };
}

// Explicit Resource Management (`await using` and `using`, Node >= 20).
if (typeof Symbol.asyncDispose === 'symbol') {
  Mnemo.prototype[Symbol.asyncDispose] = function asyncDispose() {
    return this.close();
  };
  BrainSet.prototype[Symbol.asyncDispose] = function asyncDispose() {
    return this.close();
  };
}

if (typeof Symbol.dispose === 'symbol') {
  Mnemo.prototype[Symbol.dispose] = function dispose() {
    this.closeSync();
  };
  BrainSet.prototype[Symbol.dispose] = function dispose() {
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
