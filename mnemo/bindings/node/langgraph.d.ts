import type { JsonObject, Mnemo, VisibilityLevel } from './index.js';

export interface MnemoStoreOptions {
  autoFlush?: boolean;
  agentId?: string;
  visibility?: VisibilityLevel;
}

export interface StoreItem {
  value: JsonObject;
  key: string;
  namespace: string[];
  createdAt: Date;
  updatedAt: Date;
}

export interface SearchItem extends StoreItem {
  score?: number;
}

export interface StoreSearchOptions {
  query?: string;
  filter?: Record<string, unknown>;
  limit?: number;
  offset?: number;
}

export interface NamespaceMatchCondition {
  matchType: 'prefix' | 'suffix';
  path: string[];
}

export interface ListNamespacesOptions {
  prefix?: string[];
  suffix?: string[];
  matchConditions?: NamespaceMatchCondition[];
  maxDepth?: number;
  limit?: number;
  offset?: number;
}

export interface GetOperation {
  namespace: string[];
  key: string;
}

export interface PutOperation {
  namespace: string[];
  key: string;
  value: JsonObject | null;
  index?: false | string[];
}

export interface SearchOperation {
  namespacePrefix: string[];
  query?: string;
  filter?: Record<string, unknown>;
  limit?: number;
  offset?: number;
}

export interface ListNamespacesOperation {
  prefix?: string[];
  suffix?: string[];
  matchConditions?: NamespaceMatchCondition[];
  maxDepth?: number;
  limit?: number;
  offset?: number;
}

export type StoreOperation =
  | GetOperation
  | PutOperation
  | SearchOperation
  | ListNamespacesOperation;

export class MnemoStore {
  readonly db: Mnemo;
  readonly autoFlush: boolean;

  constructor(db: Mnemo, opts?: MnemoStoreOptions);

  get(namespace: string[], key: string): Promise<StoreItem | null>;
  put(
    namespace: string[],
    key: string,
    value: JsonObject | null,
    index?: false | string[]
  ): Promise<void>;
  delete(namespace: string[], key: string): Promise<void>;
  search(
    namespacePrefix: string[],
    opts?: StoreSearchOptions
  ): Promise<SearchItem[]>;
  listNamespaces(opts?: ListNamespacesOptions): Promise<string[][]>;
  batch(operations: StoreOperation[]): Promise<unknown[]>;
}

export function encodeSlotKey(namespace: string[], key: string): string;
export function namespaceHasPrefix(namespace: string[], prefix: string[]): boolean;
export function namespaceHasSuffix(namespace: string[], suffix: string[]): boolean;
