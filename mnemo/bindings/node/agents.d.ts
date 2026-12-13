import type {
  BrainSet,
  ConfirmedVia,
  JsonObject,
  Mnemo,
} from './index.js';

export interface MnemoToolsOptions {
  autoFlush?: boolean;
  defaultTopK?: number;
  defaultMaxBytes?: number;
  defaultConfirmedOnly?: boolean;
  defaultAgentId?: string;
  confirmedVia?: ConfirmedVia;
}

export interface MnemoToolDefinition {
  name: 'recall' | 'remember' | 'why' | 'brief' | 'confirm';
  description: string;
  jsonSchema: JsonObject;
  execute: (input?: Record<string, unknown>) => Promise<unknown>;
}

export interface OpenAIAgentsFunctionTool {
  type: 'function';
  name: string;
  description: string;
  parameters: JsonObject;
  strict: false;
  invoke: (runContext: unknown, inputJson: string | Record<string, unknown>) => Promise<string>;
}

export interface MastraTool {
  id: string;
  description: string;
  inputSchema: JsonObject;
  execute: (
    arg?: { context?: Record<string, unknown> } | Record<string, unknown>
  ) => Promise<unknown>;
}

export type MastraToolSet = Record<
  'recall' | 'remember' | 'why' | 'brief' | 'confirm',
  MastraTool
>;

export function mnemoToolDefinitions(
  db: Mnemo | BrainSet,
  opts?: MnemoToolsOptions
): MnemoToolDefinition[];

export function toOpenAIAgentsTools(
  db: Mnemo | BrainSet,
  opts?: MnemoToolsOptions
): OpenAIAgentsFunctionTool[];

export function toMastraTools(
  db: Mnemo | BrainSet,
  opts?: MnemoToolsOptions
): MastraToolSet;
