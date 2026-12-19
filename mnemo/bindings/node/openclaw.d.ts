/**
 * TypeScript declarations for `mnemo-engine/openclaw` — drop-in encrypted,
 * single-file OpenClaw memory plugin (`id: "emnemo"`, `kind: "memory"`).
 */

import type {
  EmbedderCallback,
  EmbedderIdentity,
  JsonObject,
  KdfPreset,
  Mnemo,
} from './index.js';

export interface OpenClawPluginConfig {
  dbPath?: string;
  passphraseEnv?: string;
  autoRecall?: boolean;
  autoCapture?: boolean;
  maxRecallBytes?: number;
  topK?: number;
  minScore?: number;
  agentScope?: string;
  requireAgentScope?: boolean;
  allowGitKeyfile?: boolean;
}

export interface OpenClawTextResult<TDetails = Record<string, unknown>> {
  content: Array<{ type: 'text'; text: string }>;
  details: TDetails;
}

export interface OpenClawToolContext {
  agentId?: string;
  sessionKey?: string;
  sessionId?: string;
  incognito?: boolean;
  ephemeral?: boolean;
  toolAuthority?: {
    assertActive?: () => void;
    allows?: (toolName: string) => boolean;
  };
}

export interface OpenClawToolDefinition {
  name: string;
  label: string;
  description: string;
  parameters: JsonObject;
  execute(
    toolCallId: string,
    params: Record<string, unknown>
  ): Promise<OpenClawTextResult>;
}

export interface OpenClawProviderAuthority {
  kind: 'operator' | 'host' | string;
  agentId?: string;
  ownerAgentId?: string;
  audience?: {
    kind: 'owner-private' | string;
    agentId?: string;
  };
}

export interface OpenClawProviderOpenParams {
  agentId?: string;
  context: {
    authority?: OpenClawProviderAuthority;
    assertCurrent?: () => void;
    signal?: AbortSignal;
  };
}

export interface OpenClawMemoryProvider {
  capabilities: {
    sources: ['memory'];
    pagination: false;
    candidates: string[];
    projectFilter: false;
  };
  search(req: {
    query: string;
    limit?: number;
    topK?: number;
    maxBytes?: number;
  }): Promise<{
    results: Array<{
      id: string;
      path: string;
      text: string;
      snippet: string;
      score: number;
      source: 'memory';
      metadata: JsonObject;
    }>;
    items: Array<{
      id: string;
      path: string;
      text: string;
      snippet: string;
      score: number;
      source: 'memory';
      metadata: JsonObject;
    }>;
    total: number;
  }>;
  get(req: { id?: string; path?: string }): Promise<{
    id: string;
    path: string;
    text: string;
    source: 'memory';
    metadata: JsonObject;
  } | null>;
  health(): Promise<{
    ok: boolean;
    status: string;
    backend: 'emnemo';
    encrypted: boolean;
    memories: number;
  }>;
}

export interface OpenClawMemoryCapability {
  recallToolNames: ['memory_recall'];
  deterministicRecallToolName: 'memory_recall';
  providerRuntime: {
    open(params: OpenClawProviderOpenParams): Promise<{
      provider: OpenClawMemoryProvider;
    }>;
  };
}

export interface OpenClawPluginApi {
  pluginConfig?: OpenClawPluginConfig;
  config?: {
    plugins?: {
      entries?: {
        emnemo?: {
          config?: OpenClawPluginConfig;
        };
      };
    };
  };
  resolvePath?(rawPath: string): string;
  registerTool?(
    factory: (ctx?: OpenClawToolContext) => OpenClawToolDefinition,
    meta?: { name: string }
  ): void;
  registerMemoryCapability?(capability: OpenClawMemoryCapability): void;
  on?(
    eventName: string,
    handler: (
      event: Record<string, unknown>,
      ctx?: OpenClawToolContext
    ) => Promise<Record<string, unknown> | void | undefined>,
    opts?: { requiresToolAuthority?: boolean }
  ): void;
  registerService?(service: {
    id: string;
    start: () => Promise<void>;
    stop: () => Promise<void>;
  }): void;
  lifecycle?: {
    onDispose?: (fn: () => Promise<void>) => void;
  };
}

export interface OpenClawPluginRegistration {
  start: () => Promise<void>;
  stop: () => Promise<void>;
  dbPath: string;
  config: Required<Omit<OpenClawPluginConfig, 'agentScope'>> & {
    agentScope?: string;
  };
}

export interface OpenClawPluginDescriptor {
  id: 'emnemo';
  name: 'emnemo';
  description: string;
  kind: 'memory';
  configSchema: JsonObject;
  register(api: OpenClawPluginApi): OpenClawPluginRegistration;
}

export interface CreateOpenClawPluginOptions {
  config?: OpenClawPluginConfig;
  db?: Mnemo;
  closeInjectedDb?: boolean;
  embedder?: {
    callback: EmbedderCallback;
    identity: EmbedderIdentity;
    queryCallback?: EmbedderCallback;
  };
  dimensions?: number;
  kdf?: KdfPreset;
  skipKeychain?: boolean;
}

export declare const id: 'emnemo';
export declare const name: 'emnemo';
export declare const description: string;
export declare const kind: 'memory';
export declare const configSchema: JsonObject;
export declare const register: (api: OpenClawPluginApi) => OpenClawPluginRegistration;

export declare const OPENCLAW_PLUGIN_MANIFEST: JsonObject;
export declare const OPENCLAW_CONFIG_SCHEMA: JsonObject;

export declare function createOpenClawPlugin(
  opts?: CreateOpenClawPluginOptions
): OpenClawPluginDescriptor;

export declare function redactSecrets(input: string): {
  text: string;
  count: number;
};
export declare function sanitizeFrameLabel(value: unknown): string;
export declare function formatFramedRecall(
  hits: Array<{
    id?: string;
    key?: string;
    memoryType?: string;
    score?: number;
    content?: string;
  }>,
  maxBytes?: number
): { text: string; truncated: boolean };
export declare function isTrivialPrompt(text: string): boolean;
export declare function isIncognitoSession(ctx?: OpenClawToolContext): boolean;
export declare function isPromptInjection(text: string): boolean;
export declare function checkProviderReadAuthority(
  agentId: string | undefined,
  context: OpenClawProviderOpenParams['context']
): { kind: 'operator' | 'owner-private'; scopedAgentId?: string };
export declare function isInsideGitCheckout(targetPath: string): boolean;
export declare function ensureKeyfile(
  dbDir: string,
  opts?: { allowGitKeyfile?: boolean }
): Buffer;
export declare function resolveDbPath(
  rawPath: string | undefined,
  api?: Pick<OpenClawPluginApi, 'resolvePath'>
): string;

declare const defaultPlugin: OpenClawPluginDescriptor;
export default defaultPlugin;
