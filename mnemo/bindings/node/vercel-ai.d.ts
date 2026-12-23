import type { BrainSet, JsonObject, Mnemo, VisibilityLevel } from './index.js';
import type { MnemoToolsOptions } from './agents.js';

export interface VercelAIMnemoToolsOptions<TSchema = JsonObject>
  extends MnemoToolsOptions {
  /**
   * Optional schema wrapper (e.g. `jsonSchema` imported from `'ai'`) applied to
   * each tool's raw JSON Schema before attaching to `inputSchema`.
   */
  schemaFactory?: (schema: JsonObject) => TSchema;
}

export interface VercelAITool<TSchema = JsonObject> {
  description: string;
  inputSchema: TSchema;
  execute: (input?: Record<string, unknown>) => Promise<unknown>;
}

export type VercelAIMnemoToolSet<TSchema = JsonObject> = Record<
  'recall' | 'remember' | 'why' | 'brief' | 'confirm',
  VercelAITool<TSchema>
>;

export type MiddlewareSpecificationVersion = 'v2' | 'v3';

export interface MnemoMiddlewareOptions {
  /** Vercel AI SDK middleware spec version (`'v2'` for AI SDK v5, `'v3'` for AI SDK v6). Default `'v2'`. */
  specificationVersion?: MiddlewareSpecificationVersion;
  /** Enable automatic budgeted recall injection in `transformParams`. Default `true`. */
  injectRecall?: boolean;
  topK?: number;
  maxBytes?: number;
  confirmedOnly?: boolean;
  visibility?: Array<VisibilityLevel | 'all'>;
  /** Optional agent scope enforced on recall injection and cache isolation. */
  agentId?: string;
  /** Alias for `agentId` for parity with `MnemoToolsOptions`. */
  defaultAgentId?: string;
  /** Fail closed at construction if neither `agentId` nor `defaultAgentId` is set. */
  requireAgentScope?: boolean;
  /** Enable encrypted LLM result caching in `wrapGenerate`. Default `true`. */
  cache?: boolean;
  cacheNamespace?: string;
  cacheTtlSecs?: number;
  cacheModel?: string;
  cacheKeyFn?: (params: Record<string, unknown>, modelTag?: string) => string;
  autoFlushCache?: boolean;
}

export interface MnemoLanguageModelMiddleware {
  specificationVersion: MiddlewareSpecificationVersion;
  transformParams: <TParams extends Record<string, unknown>>(args: {
    params: TParams;
    type?: string;
    model?: unknown;
  }) => Promise<TParams>;
  wrapGenerate: <TResult>(args: {
    doGenerate: () => Promise<TResult>;
    doStream?: () => Promise<unknown>;
    params: Record<string, unknown>;
    model?: unknown;
  }) => Promise<TResult>;
}

export function mnemoTools<TSchema = JsonObject>(
  db: Mnemo | BrainSet,
  opts?: VercelAIMnemoToolsOptions<TSchema>
): VercelAIMnemoToolSet<TSchema>;

export function mnemoMiddleware(
  db: Mnemo | BrainSet,
  opts?: MnemoMiddlewareOptions
): MnemoLanguageModelMiddleware;

export function sanitizeRecallLabel(raw: unknown, maxLen?: number): string;

export function formatRecallContext(
  hits: ReadonlyArray<{ badge?: unknown; key?: unknown; content?: unknown }>
): string;
