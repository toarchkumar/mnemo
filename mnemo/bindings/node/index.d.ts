/**
 * TypeScript declarations for `mnemo-engine` — encrypted, single-file agent
 * memory and decision provenance for Node.js (>= 20 LTS), Bun, and Deno.
 */

export type VectorInput = Float32Array | number[];
export type MemoryType = 'episodic' | 'semantic' | 'procedural' | 'working';
export type VisibilityLevel = 'public' | 'team' | 'private';
export type EpistemicLabel =
  | 'fact'
  | 'unconfirmed'
  | 'hypothesis'
  | 'stale'
  | 'superseded'
  | 'unknown';
export type WriteOutcome = 'added' | 'superseded' | 'updated' | 'unchanged';
export type EssenceSection = 'state' | 'decisions' | 'open' | 'next' | 'timeline';
export type AttachMode = 'ro' | 'rw';
export type KdfPreset = 'default' | 'secure' | 'fast';
export type ConfirmedVia = 'cli' | 'mcp' | 'inspect' | 'git-commit';

export type JsonPrimitive = string | number | boolean | null;
export type JsonValue = JsonPrimitive | JsonObject | JsonValue[];
export interface JsonObject {
  [key: string]: JsonValue;
}

export interface MetadataFilterOperators {
  $exists?: boolean;
  $in?: JsonValue[];
  $gte?: number;
  $lte?: number;
}

export interface RecallFilter {
  sessionId?: string;
  session_id?: string;
  metadata?: Record<string, JsonValue | MetadataFilterOperators>;
}

export interface OpenOptions {
  passphrase?: string;
  key?: Uint8Array;
  readOnly?: boolean;
  shared?: boolean;
  allowNetworkFs?: boolean;
  lockTimeoutMs?: number;
}

export interface CreateOptions {
  dimensions?: number;
  kdf?: KdfPreset;
  key?: Uint8Array;
}

export interface KeychainOpenOptions {
  readOnly?: boolean;
  shared?: boolean;
  allowNetworkFs?: boolean;
  lockTimeoutMs?: number;
}

export interface SharedOpenOptions {
  passphrase?: string;
  key?: Uint8Array;
  allowNetworkFs?: boolean;
  lockTimeoutMs?: number;
}

export interface EmbedderIdentity {
  name: string;
  dimensions: number;
  normalize?: boolean;
  queryConvention?: string;
}

export type EmbedderCallback = (
  texts: string[]
) => VectorInput[] | Promise<VectorInput[]>;

export interface RememberOptions {
  memoryType?: MemoryType;
  importance?: number;
  agentId?: string;
  sessionId?: string;
  ttlSecs?: number;
  shared?: boolean;
  metadata?: JsonObject;
  visibility?: VisibilityLevel;
  asOf?: number;
  reviewBy?: number;
  refs?: string[];
  links?: string[];
  epistemic?: 'fact' | 'hypothesis';
  confirm?: boolean;
  confirmedBy?: string;
  pinned?: boolean;
  pinScope?: string;
}

export interface RememberTextOptions extends RememberOptions {
  key?: string;
}

export interface UpdateOptions {
  content?: string;
  vector?: VectorInput;
  importance?: number;
  ttlSecs?: number;
  clearTtl?: boolean;
  metadataSet?: JsonObject;
  metadataRemove?: string[];
  visibility?: VisibilityLevel;
  pinned?: boolean;
  pinScope?: string | null;
}

export interface RecallOptions {
  topK?: number;
  maxBytes?: number;
  memoryTypes?: MemoryType[];
  agentId?: string;
  filter?: RecallFilter;
  confirmedOnly?: boolean;
  visibility?: Array<VisibilityLevel | 'all'>;
  keywords?: string;
  trackAccess?: boolean;
}

export interface ConfirmOptions {
  refs?: string[];
  confirmedBy?: string;
  confirmedVia?: ConfirmedVia;
}

export interface WhyOptions {
  asOf?: number;
  between?: string;
  budgetBytes?: number;
  workdir?: string;
  brain?: string;
  agentId?: string;
}

export interface BriefOptions {
  since?: string;
  refPrefix?: string;
  pr?: boolean;
  budgetBytes?: number;
  workdir?: string;
}

export interface ThreadTurnInput {
  turnId: string;
  role: string;
  content: string;
  timestamp?: number;
}

export interface ThreadSearchOptions {
  threadId?: string;
  topK?: number;
  maxBytes?: number;
  visibility?: Array<VisibilityLevel | 'all'>;
  vector?: VectorInput;
  contextTurns?: number;
}

export interface ThreadReadOptions {
  fromSeq?: number;
  toSeq?: number;
  maxBytes?: number;
}

export interface EssenceRenderOptions {
  thread?: string;
  project?: boolean;
  maxBytes?: number;
  withIds?: boolean;
}

export interface EssenceAddOptions {
  section: EssenceSection;
  text: string;
  thread?: string;
  project?: boolean;
  refs?: string[];
  vector?: VectorInput;
}

export interface EssenceUpdateOptions {
  text?: string;
  status?: string;
  refs?: string[];
}

export interface CachePutOptions {
  ttlSecs?: number;
  contentType?: string;
  costHintMs?: number;
}

export interface SemanticCachePutOptions {
  model: string;
  ttlSecs?: number;
  contentType?: string;
  costHintMs?: number;
}

export interface SemanticCacheGetOptions {
  model: string;
  threshold?: number;
}

export interface BrainSetOpenOptions {
  passphrase?: string;
  key?: Uint8Array;
  allowNetworkFs?: boolean;
  lockTimeoutMs?: number;
}

export interface AttachOptions {
  mode?: AttachMode;
  passphrase?: string;
  key?: Uint8Array;
}

export interface FederatedRecallOptions {
  topK?: number;
  maxBytes?: number;
  brain?: string;
  memoryTypes?: MemoryType[];
  agentId?: string;
  filter?: RecallFilter;
  keywords?: string;
  visibility?: Array<VisibilityLevel | 'all'>;
  confirmedOnly?: boolean;
}

export interface BrainSetRememberOptions {
  memoryType?: MemoryType;
  brain?: string;
  vector?: VectorInput;
  agentId?: string;
  importance?: number;
  sessionId?: string;
  ttlSecs?: number;
  shared?: boolean;
  metadata?: JsonObject;
  key?: string;
  visibility?: VisibilityLevel;
  refs?: string[];
  links?: string[];
  epistemic?: 'fact' | 'hypothesis';
  confirm?: boolean;
  confirmedBy?: string;
  pinned?: boolean;
  pinScope?: string;
}

// =========================================================================
// Output Types
// =========================================================================

export interface RecallHit {
  id: string;
  content: string;
  memoryType: MemoryType;
  score: number;
  similarity: number;
  importance: number;
  agent: string;
  session?: string | null;
  createdAt: number;
  key?: string | null;
  epistemic: EpistemicLabel;
  badge: string;
  refs: string[];
  metadata: JsonObject;
}

export interface RecallResponse {
  hits: RecallHit[];
  truncated: boolean;
  hint?: string | null;
}

export interface MemoryObject {
  id: string;
  content: string;
  memoryType: MemoryType;
  vector: Float32Array;
  importance: number;
  agent: string;
  session?: string | null;
  createdAt: number;
  accessCount: number;
  key?: string | null;
  epistemic: EpistemicLabel;
  badge: string;
  refs: string[];
  links: string[];
  visibility: VisibilityLevel;
  metadata: JsonObject;
}

export interface KeyedWriteResult {
  id: string;
  outcome: WriteOutcome;
}

export interface DbStats {
  memories: number;
  deleted: number;
  dimensions: number;
  fileBytes: number;
  encrypted: boolean;
  walPages: number;
  recallMode: string;
}

export interface VerifyReport {
  ok: boolean;
  records: number;
  zeroVectorMemories: number;
  keywordTokenizer?: string | null;
}

export interface CompactReport {
  before: number;
  after: number;
  cacheBefore: number;
  cacheAfter: number;
  zeroVectorManifests: number;
  zeroVectorMemories: number;
  foldedMarkerTurns: number;
}

export interface SnapshotObject {
  txnId: number;
  createdAt: number;
  memoryCount: number;
}

export interface WhyEntry {
  id: string;
  key?: string | null;
  content: string;
  epistemic: EpistemicLabel;
  badge: string;
  createdAt: number;
  updatedAt?: number | null;
  invalidAt?: number | null;
  refs: string[];
  links: string[];
  matchReason: string;
  score?: number | null;
  brain?: string | null;
  brainMode?: string | null;
  staleReasons?: string[] | null;
  supersededBy?: string | null;
  confirmedBy?: string | null;
  confirmedAt?: number | null;
}

export interface WhyRelatedTask {
  slug: string;
  title: string;
  status: string;
  refs: string[];
  updatedAt: number;
}

export interface WhyRelatedFinding {
  id: string;
  category: string;
  priority: string;
  status: string;
  title: string;
  refs: string[];
}

export interface WhyOpenQuestion {
  id: string;
  content: string;
  createdAt: number;
}

export interface WhyReport {
  target: string;
  asOf?: number | null;
  status: string;
  statusBadge: string;
  facts: WhyEntry[];
  unconfirmed: WhyEntry[];
  hypotheses: WhyEntry[];
  history: WhyEntry[];
  relatedTasks: WhyRelatedTask[];
  relatedFindings: WhyRelatedFinding[];
  openQuestions: WhyOpenQuestion[];
  federated: boolean;
  degraded: string[];
  truncated: boolean;
  rendered: string;
}

export interface WikiCounts {
  decisions: number;
  deadEnds: number;
  lessons: number;
  invariants: number;
  hypotheses: number;
  totalLive: number;
}

export interface WikiRenderResult {
  files: Record<string, string>;
  counts: WikiCounts;
}

export interface BriefReport {
  sinceLabel?: string | null;
  sinceTs?: number | null;
  refPrefix?: string | null;
  facts: WhyEntry[];
  unconfirmed: WhyEntry[];
  hypotheses: WhyEntry[];
  supersededOrStale: WhyEntry[];
  unknowns: string[];
  prTrailers: string[];
  truncated: boolean;
  markdown: string;
}

export interface IngestReport {
  addedRecords: number;
  skippedExistingTurns: number;
  truncatedTurns: number;
  chunkedTurns: number;
}

export interface ThreadSummary {
  threadId: string;
  turnCount: number;
  realTurnCount: number;
  essenceItems: number;
  firstTs: number;
  lastTs: number;
  essencePreview?: string | null;
}

export interface TurnContextSnippet {
  seq: number;
  role: string;
  content: string;
}

export interface ThreadSearchHit {
  threadId: string;
  turnSeq: number;
  turnId: string;
  role: string;
  snippet: string;
  score: number;
  createdAt: number;
  precedingContext?: TurnContextSnippet[];
}

export interface ThreadReadTurn {
  turnSeq: number;
  turnId: string;
  role: string;
  content: string;
  createdAt: number;
  markersOnly: boolean;
}

export interface ThreadReadResult {
  threadId: string;
  totalTurnsInRange: number;
  returnedTurns: number;
  turns: ThreadReadTurn[];
  truncated: boolean;
  nextSeq?: number | null;
}

export interface CacheValue {
  value: Buffer;
  contentType: string;
  createdAt: number;
  accessedAt: number;
  accessCount: number;
  ttlSecs?: number | null;
  similarity?: number | null;
}

export interface CacheStats {
  entries: number;
  bytes: number;
  hits: number;
  misses: number;
  hitRate: number;
  evictions: number;
}

export interface BuildInfo {
  version: string;
  target: string;
  aesBackend: string;
  polyvalBackend: string;
}

export interface BuiltinEmbedderInfo {
  available: boolean;
  installed: boolean;
  name?: string | null;
  dimensions?: number | null;
  cacheDir?: string | null;
}

export interface FederatedHit {
  id: string;
  content: string;
  memoryType: MemoryType;
  score: number;
  similarity: number;
  importance: number;
  agent: string;
  createdAt: number;
  key?: string | null;
  epistemic: EpistemicLabel;
  badge: string;
  refs: string[];
  metadata: JsonObject;
  brain: string;
  brainMode: AttachMode;
  lexicalFallback: boolean;
}

export interface BrainRecallStatus {
  alias: string;
  mode: AttachMode;
  healthy: boolean;
  hitCount: number;
  degradedLexical: boolean;
  degradedReason?: string | null;
}

export interface FederatedRecallResult {
  hits: FederatedHit[];
  truncated: boolean;
  brains: BrainRecallStatus[];
}

export interface BrainStatus {
  alias: string;
  mode: AttachMode;
  path?: string | null;
  bound?: boolean | null;
  healthy: boolean;
  degradedReason?: string | null;
  embedderCompatible?: boolean | null;
  count?: number | null;
  dimensions?: number | null;
  embedder?: string | null;
}

export interface BrainSetStatus {
  primary: BrainStatus;
  attached: BrainStatus[];
}

export type PolicyMode = 'off' | 'redact' | 'reject';
export type TurnPolicy = 'archive' | 'drop' | 'expire_after';

export interface CommitFactInput {
  content: string;
  memoryType?: MemoryType;
  vector?: VectorInput;
  key?: string;
  agentId?: string;
  sessionId?: string;
  importance?: number;
  ttlSecs?: number | string;
  expires?: number | string;
  shared?: boolean;
  metadata?: JsonObject;
  visibility?: VisibilityLevel;
  asOf?: number | string;
  reviewBy?: number | string;
  refs?: string[];
  links?: string[];
  epistemic?: 'fact' | 'hypothesis';
  sourceThread?: string;
  sourceTurns?: string[];
  confirm?: boolean;
  confirmedBy?: string;
  confirmedVia?: ConfirmedVia;
  pinned?: boolean;
  pinScope?: string;
}

export interface CommitEssenceOpInput {
  kind: 'add' | 'append_timeline' | 'update' | 'resolve' | 'remove';
  thread?: string;
  project?: boolean;
  section?: EssenceSection;
  id?: string;
  text?: string;
  refs?: string[];
}

export interface CommitBatchInput {
  facts?: CommitFactInput[];
  essenceOps?: CommitEssenceOpInput[];
  turns?: ThreadTurnInput[];
  threadId?: string;
  turnPolicy?: TurnPolicy;
  turnPolicyTtl?: number;
  eventId?: string;
  commitMessage?: string;
  message?: string;
  dryRun?: boolean;
}

export interface CommitFactOutcome {
  key?: string | null;
  id?: string | null;
  outcome: WriteOutcome;
  confirmed: boolean;
}

export interface CommitReport {
  factsAdded: number;
  factsSuperseded: number;
  factsUnchanged: number;
  essenceOpsApplied: number;
  essenceOpsUnchanged: number;
  turnsAdded: number;
  turnsSkipped: number;
  turnsTruncated: number;
  turnsChunked: number;
  alreadyApplied: boolean;
  dryRun: boolean;
  eventId?: string | null;
  commitMessage?: string | null;
  eventDigest?: string | null;
  txnId?: number | null;
  factOutcomes: CommitFactOutcome[];
}

export interface PinnedOptions {
  scope?: string;
  budgetBytes?: number;
  unlimited?: boolean;
  visibility?: Array<VisibilityLevel | 'all'>;
}

export interface PinnedItem {
  id: string;
  key?: string | null;
  pinScope?: string | null;
  epistemic: EpistemicLabel;
  content: string;
  refs: string[];
  updatedAt: number;
  renderedBytes: number;
}

export interface PinnedScopeSummary {
  scope?: string | null;
  count: number;
  bytes: number;
}

export interface PinnedReport {
  scope?: string | null;
  items: PinnedItem[];
  totalBytes: number;
  scopes: PinnedScopeSummary[];
  rendered: string;
}

export interface PrivacyPolicy {
  secrets: PolicyMode;
  pii: PolicyMode;
  customMode: PolicyMode;
  customPatterns: string[];
  ignore: string[];
  protectReadOnly: string[];
}

export interface PolicyInspection {
  policy: PrivacyPolicy;
  mergeConflict: boolean;
}

// =========================================================================
// Typed Error Classes
// =========================================================================

export class MnemoError extends Error {
  readonly code: string;
  constructor(message: string, code?: string, cause?: unknown);
}
export class FormatTooOldError extends MnemoError {}
export class UnsupportedVersionError extends MnemoError {}
export class EmbedderMismatchError extends MnemoError {}
export class WrongPassphraseError extends MnemoError {}
export class LockedError extends MnemoError {}
export class ReadOnlyError extends MnemoError {}
export class NeedsWriteOpenError extends MnemoError {}
export class CorruptError extends MnemoError {}
export class NotAMnemoFileError extends MnemoError {}
export class NotFoundError extends MnemoError {}
export class DimensionMismatchError extends MnemoError {}
export class InvalidArgumentError extends MnemoError {}
export class ClosedError extends MnemoError {}
export class CancelledError extends MnemoError {}
export class UnsupportedError extends MnemoError {}
export class MaybeStoredError extends MnemoError {}
export class ReplacedError extends MnemoError {}
export class ReplacedDuringWriteError extends MnemoError {}

// =========================================================================
// Core Classes
// =========================================================================

export class Mnemo {
  private constructor();

  static create(
    path: string,
    passphrase: string,
    opts?: number | CreateOptions
  ): Promise<Mnemo>;
  static open(
    path: string,
    passphraseOrOpts?: string | OpenOptions
  ): Promise<Mnemo>;
  static openWithKeychain(
    path: string,
    opts?: KeychainOpenOptions
  ): Promise<Mnemo>;
  static openShared(
    path: string,
    passphraseOrOpts?: string | SharedOpenOptions
  ): Promise<Mnemo>;
  static openSync(
    path: string,
    passphraseOrOpts?: string | OpenOptions
  ): Mnemo;

  useBuiltinEmbedder(): Promise<void>;
  setEmbedder(
    callback: EmbedderCallback,
    identity: EmbedderIdentity,
    queryCallback?: EmbedderCallback
  ): void;

  remember(
    content: string,
    vector: VectorInput,
    opts?: RememberOptions
  ): Promise<string>;
  rememberText(text: string, opts?: RememberTextOptions): Promise<string>;
  rememberKeyed(
    key: string,
    text: string,
    opts?: RememberOptions,
    vector?: VectorInput
  ): Promise<KeyedWriteResult>;
  update(id: string, opts: UpdateOptions): Promise<WriteOutcome>;
  get(id: string): Promise<MemoryObject>;
  delete(id: string): Promise<void>;
  forget(id: string): Promise<void>;
  history(key: string, agentId?: string): Promise<MemoryObject[]>;
  memories(): Promise<MemoryObject[]>;
  recall(vector: VectorInput, opts?: RecallOptions): Promise<RecallHit[]>;
  recallBudgeted(
    vector: VectorInput,
    opts?: RecallOptions
  ): Promise<RecallResponse>;
  recallText(query: string, opts?: RecallOptions): Promise<RecallHit[]>;
  recallTextBudgeted(
    query: string,
    opts?: RecallOptions
  ): Promise<RecallResponse>;
  flush(): Promise<void>;
  len(): Promise<number>;
  stats(): Promise<DbStats>;
  about(visibility?: Array<VisibilityLevel | 'all'>): Promise<MemoryObject[]>;
  verify(): Promise<VerifyReport>;
  compact(): Promise<CompactReport>;
  snapshots(): Promise<SnapshotObject[]>;
  restore(txnId: number): Promise<SnapshotObject>;
  restoreTo(txnId: number): Promise<SnapshotObject>;

  confirm(idOrKey: string, opts?: ConfirmOptions): Promise<MemoryObject>;
  why(target: string, opts?: WhyOptions): Promise<WhyReport>;
  brief(opts?: BriefOptions): Promise<BriefReport>;
  renderWiki(): Promise<WikiRenderResult>;

  threadAppend(
    threadId: string,
    turns: ThreadTurnInput[],
    vectors?: VectorInput[]
  ): Promise<IngestReport>;
  threadList(limit?: number): Promise<ThreadSummary[]>;
  threadSearch(
    query: string,
    opts?: ThreadSearchOptions
  ): Promise<ThreadSearchHit[]>;
  threadRead(
    threadId: string,
    opts?: ThreadReadOptions
  ): Promise<ThreadReadResult>;

  essenceRender(opts?: EssenceRenderOptions): Promise<string>;
  essenceAdd(opts: EssenceAddOptions): Promise<string>;
  essenceUpdate(id: string, opts: EssenceUpdateOptions): Promise<WriteOutcome>;
  essenceResolve(id: string): Promise<WriteOutcome>;

  cachePut(
    namespace: string,
    key: string,
    value: Buffer | string,
    opts?: CachePutOptions
  ): Promise<void>;
  cacheGet(namespace: string, key: string): Promise<CacheValue | null>;
  cachePutSemantic(
    namespace: string,
    key: string,
    vector: VectorInput,
    value: Buffer | string,
    opts: SemanticCachePutOptions
  ): Promise<void>;
  cacheGetSemantic(
    namespace: string,
    queryVector: VectorInput,
    opts: SemanticCacheGetOptions
  ): Promise<CacheValue | null>;
  cacheStats(namespace?: string): Promise<CacheStats>;

  commitDeltas(batch: CommitBatchInput): Promise<CommitReport>;
  pinned(opts?: PinnedOptions): Promise<PinnedReport>;
  policy(): Promise<PolicyInspection>;

  close(): Promise<void>;
  closeSync(): void;

  recallSync(vector: VectorInput, opts?: RecallOptions): RecallHit[];
  getSync(id: string): MemoryObject;
  cacheGetSync(namespace: string, key: string): CacheValue | null;

  [Symbol.asyncDispose](): Promise<void>;
  [Symbol.dispose](): void;
}

/** Preview-binding compatibility alias for {@link Mnemo}. */
export { Mnemo as Database };

export class BrainSet {
  constructor(
    primaryPath?: string | null,
    passphraseOrOpts?: string | BrainSetOpenOptions
  );
  static open(
    primaryPath?: string | null,
    passphraseOrOpts?: string | BrainSetOpenOptions
  ): Promise<BrainSet>;

  useBuiltinEmbedder(): Promise<void>;
  setEmbedder(
    callback: EmbedderCallback,
    identity: EmbedderIdentity,
    queryCallback?: EmbedderCallback
  ): void;
  attach(alias: string, path: string, opts?: AttachOptions): Promise<void>;
  recall(
    vector: VectorInput,
    opts?: FederatedRecallOptions
  ): Promise<FederatedRecallResult>;
  recallText(
    query: string,
    opts?: FederatedRecallOptions
  ): Promise<FederatedRecallResult>;
  rememberText(
    text: string,
    opts?: BrainSetRememberOptions
  ): Promise<KeyedWriteResult>;
  why(target: string, opts?: WhyOptions): Promise<WhyReport>;
  status(): Promise<BrainSetStatus>;
  close(): Promise<void>;
  closeSync(): void;

  [Symbol.asyncDispose](): Promise<void>;
  [Symbol.dispose](): void;
}

export function buildInfo(): BuildInfo;
export function generateKey(): Buffer;
export function builtinEmbedderInfo(): BuiltinEmbedderInfo;
export function installBuiltinEmbedder(): Promise<string>;
export function compactFile(
  path: string,
  passphraseOrKey: string | Uint8Array
): Promise<CompactReport>;
