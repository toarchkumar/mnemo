'use strict';

/**
 * Zero-dependency LangGraph.js `BaseStore` adapter for `mnemo-engine` (`REV-033.3`).
 *
 * Stores items as deterministic keyed records (`lg:<encoded_segments>::<encoded_key>`)
 * inside an encrypted `.mnemo` file with strict namespace segment-boundary
 * isolation so `['user_1']` NEVER matches `['user_10']`.
 */

const LG_PREFIX = 'lg:';
const META_STORE = '_lg.store';
const META_NS = '_lg.namespace';
const META_KEY = '_lg.key';
const META_VALUE = '_lg.value';
const META_CREATED = '_lg.created_at';
const META_UPDATED = '_lg.updated_at';

function validateNamespace(namespace, { allowWildcard = false } = {}) {
  if (!Array.isArray(namespace)) {
    throw new TypeError('namespace must be an array of non-empty strings');
  }
  for (let i = 0; i < namespace.length; i++) {
    const seg = namespace[i];
    if (typeof seg !== 'string' || seg.length === 0) {
      throw new RangeError(`namespace segment [${i}] must be a non-empty string`);
    }
    if (seg.includes('\0')) {
      throw new RangeError(`namespace segment [${i}] must not contain NUL bytes`);
    }
    if (!allowWildcard && seg === '*') {
      throw new RangeError(`namespace segment [${i}] cannot be wildcard '*' for concrete operations`);
    }
  }
  return namespace.slice();
}

function validateKey(key) {
  if (typeof key !== 'string' || key.length === 0) {
    throw new RangeError('key must be a non-empty string');
  }
  if (key.includes('\0')) {
    throw new RangeError('key must not contain NUL bytes');
  }
  return key;
}

/**
 * Unambiguous injective slot-key encoding:
 * `['user_1', 'prefs']`, `'theme'` -> `'lg:user_1/prefs::theme'`
 * `['a/b', 'c:d']`, `'k::1'`       -> `'lg:a%2Fb/c%3Ad::k%3A%3A1'`
 */
function encodeSlotKey(namespace, key) {
  const nsPart = namespace.map((seg) => encodeURIComponent(seg)).join('/');
  return `${LG_PREFIX}${nsPart}::${encodeURIComponent(key)}`;
}

/** Strict segment-boundary prefix match (`['user_1']` NEVER matches `['user_10']`). */
function namespaceHasPrefix(namespace, prefix) {
  if (!prefix || prefix.length === 0) {
    return true;
  }
  if (namespace.length < prefix.length) {
    return false;
  }
  for (let i = 0; i < prefix.length; i++) {
    if (prefix[i] !== '*' && namespace[i] !== prefix[i]) {
      return false;
    }
  }
  return true;
}

/** Strict segment-boundary suffix match. */
function namespaceHasSuffix(namespace, suffix) {
  if (!suffix || suffix.length === 0) {
    return true;
  }
  if (namespace.length < suffix.length) {
    return false;
  }
  const offset = namespace.length - suffix.length;
  for (let i = 0; i < suffix.length; i++) {
    if (suffix[i] !== '*' && namespace[offset + i] !== suffix[i]) {
      return false;
    }
  }
  return true;
}

function namespacesEqual(a, b) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function isSuperseded(meta) {
  return Boolean(meta && (meta['_mnemo.superseded_by'] || meta['_mnemo.invalid_at'] !== undefined));
}

function extractItemFromRecord(rec) {
  if (!rec || !rec.metadata || rec.metadata[META_STORE] !== true) {
    return null;
  }
  const meta = rec.metadata;
  if (isSuperseded(meta)) {
    return null;
  }
  const ns = meta[META_NS];
  const key = meta[META_KEY];
  if (!Array.isArray(ns) || typeof key !== 'string') {
    return null;
  }
  const createdAt =
    typeof meta[META_CREATED] === 'string'
      ? new Date(meta[META_CREATED])
      : new Date((rec.createdAt || 0) * 1000);
  const updatedAt =
    typeof meta[META_UPDATED] === 'string' ? new Date(meta[META_UPDATED]) : createdAt;

  return {
    value: meta[META_VALUE] !== undefined ? meta[META_VALUE] : {},
    key,
    namespace: ns.slice(),
    createdAt,
    updatedAt,
  };
}

function matchesFilter(value, filter) {
  if (!filter || typeof filter !== 'object') {
    return true;
  }
  if (!value || typeof value !== 'object') {
    return false;
  }
  for (const [field, expected] of Object.entries(filter)) {
    const actual = value[field];
    if (expected && typeof expected === 'object' && !Array.isArray(expected)) {
      const ops = Object.keys(expected);
      const isOperatorObj = ops.length > 0 && ops.every((k) => k.startsWith('$'));
      if (isOperatorObj) {
        for (const [op, rhs] of Object.entries(expected)) {
          if (op === '$eq') {
            if (actual !== rhs) return false;
          } else if (op === '$ne') {
            if (actual === rhs) return false;
          } else if (op === '$gt') {
            if (!(typeof actual === 'number' && actual > rhs)) return false;
          } else if (op === '$gte') {
            if (!(typeof actual === 'number' && actual >= rhs)) return false;
          } else if (op === '$lt') {
            if (!(typeof actual === 'number' && actual < rhs)) return false;
          } else if (op === '$lte') {
            if (!(typeof actual === 'number' && actual <= rhs)) return false;
          } else if (op === '$in') {
            if (!(Array.isArray(rhs) && rhs.includes(actual))) return false;
          } else {
            // RB-027.4: reject unrecognized '$' operators instead of silently passing.
            return false;
          }
        }
        continue;
      }
    }
    if (JSON.stringify(actual) !== JSON.stringify(expected)) {
      return false;
    }
  }
  return true;
}

function buildIndexableText(namespace, key, value, index) {
  if (index === false) {
    return `${namespace.join(' ')} ${key}`.trim();
  }
  const parts = [];
  if (Array.isArray(index) && index.length > 0 && value && typeof value === 'object') {
    for (const fieldPath of index) {
      const segs = String(fieldPath).split('.');
      let cur = value;
      for (const s of segs) {
        if (cur && typeof cur === 'object' && s in cur) {
          cur = cur[s];
        } else {
          cur = undefined;
          break;
        }
      }
      if (cur !== undefined) {
        parts.push(typeof cur === 'string' ? cur : JSON.stringify(cur));
      }
    }
  } else {
    parts.push(typeof value === 'string' ? value : JSON.stringify(value));
  }
  const body = parts.join(' ').trim();
  return body.length > 0 ? body : `${namespace.join(' ')} ${key}`.trim();
}

/** Deterministic non-zero unit vector fallback when db has no embedder registered. */
function fallbackUnitVector(text, dimensions) {
  const dim = Math.max(1, dimensions);
  const v = new Float32Array(dim);
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    v[i % dim] += ((code % 31) + 1) / 31;
  }
  v[0] += 0.5;
  let normSq = 0;
  for (let i = 0; i < dim; i++) normSq += v[i] * v[i];
  const norm = Math.sqrt(normSq) || 1;
  for (let i = 0; i < dim; i++) v[i] /= norm;
  return v;
}

/**
 * LangGraph.js `BaseStore`-compatible encrypted store backed by a `Mnemo` file.
 */
class MnemoStore {
  constructor(db, opts = {}) {
    if (!db || typeof db !== 'object') {
      throw new TypeError('new MnemoStore(db, opts?) requires a Mnemo handle');
    }
    this.db = db;
    this.autoFlush = opts.autoFlush !== false;
    this.agentId = opts.agentId;
    this.visibility = opts.visibility ?? 'team';
    this._cachedDims = null;
  }

  async _dimensions() {
    if (this._cachedDims !== null) {
      return this._cachedDims;
    }
    const st = await this.db.stats();
    this._cachedDims = st.dimensions;
    return this._cachedDims;
  }

  async _maybeFlush() {
    if (this.autoFlush && typeof this.db.flush === 'function') {
      await this.db.flush();
    }
  }

  /** Retrieve a single item by exact `(namespace, key)`, or `null` if absent. */
  async get(namespace, key) {
    const ns = validateNamespace(namespace);
    const k = validateKey(key);
    const slotKey = encodeSlotKey(ns, k);
    const chain = await this.db.history(slotKey, this.agentId);
    if (!Array.isArray(chain) || chain.length === 0) {
      return null;
    }
    const item = extractItemFromRecord(chain[0]);
    if (!item || !namespacesEqual(item.namespace, ns) || item.key !== k) {
      return null;
    }
    return item;
  }

  /** Store or update an item at `(namespace, key)`. Passing `value === null` deletes it. */
  async put(namespace, key, value, index) {
    const ns = validateNamespace(namespace);
    const k = validateKey(key);
    if (value === null) {
      await this.delete(ns, k);
      return;
    }
    if (typeof value !== 'object' || Array.isArray(value)) {
      throw new TypeError('MnemoStore.put value must be a plain JSON object or null');
    }

    const slotKey = encodeSlotKey(ns, k);
    const nowIso = new Date().toISOString();
    let createdIso = nowIso;
    const existing = await this.get(ns, k);
    if (existing && existing.createdAt instanceof Date && !Number.isNaN(existing.createdAt.getTime())) {
      createdIso = existing.createdAt.toISOString();
    }

    const text = buildIndexableText(ns, k, value, index);
    const meta = {
      [META_STORE]: true,
      [META_NS]: ns,
      [META_KEY]: k,
      [META_VALUE]: value,
      [META_CREATED]: createdIso,
      [META_UPDATED]: nowIso,
    };
    // RB-027.4: stamp per-segment metadata keys (`_lg.s0`, `_lg.s1`, ...) so
    // `search()` filters tenant namespaces BEFORE topK truncation.
    for (let i = 0; i < ns.length; i++) {
      meta[`_lg.s${i}`] = ns[i];
    }
    const writeOpts = {
      memoryType: 'semantic',
      visibility: this.visibility,
      metadata: meta,
    };
    if (this.agentId !== undefined) {
      writeOpts.agentId = this.agentId;
    }

    try {
      await this.db.rememberKeyed(slotKey, text, writeOpts);
    } catch (err) {
      // If no embedder is registered on the handle, fall back cleanly to a
      // deterministic unit vector so exact get/put/filter/listNamespaces still work.
      if (err && typeof err.message === 'string' && err.message.includes('setEmbedder')) {
        const dims = await this._dimensions();
        const vec = fallbackUnitVector(text, dims);
        await this.db.rememberKeyed(slotKey, text, writeOpts, vec);
      } else {
        throw err;
      }
    }
    await this._maybeFlush();
  }

  /** Delete an item by exact `(namespace, key)`. Idempotent if absent. */
  async delete(namespace, key) {
    const ns = validateNamespace(namespace);
    const k = validateKey(key);
    const slotKey = encodeSlotKey(ns, k);
    const chain = await this.db.history(slotKey, this.agentId);
    if (!Array.isArray(chain) || chain.length === 0) {
      return;
    }
    for (const rec of chain) {
      await this.db.delete(rec.id);
    }
    await this._maybeFlush();
  }

  async _allLiveItems() {
    const all = await this.db.memories();
    const bySlot = new Map();
    for (const rec of all) {
      const item = extractItemFromRecord(rec);
      if (!item) continue;
      if (this.agentId !== undefined && rec.agent !== this.agentId) continue;
      const slot = encodeSlotKey(item.namespace, item.key);
      const prev = bySlot.get(slot);
      if (!prev || item.updatedAt.getTime() >= prev.updatedAt.getTime()) {
        bySlot.set(slot, item);
      }
    }
    return Array.from(bySlot.values());
  }

  /**
   * Search items strictly under `namespacePrefix` (segment-boundary safe:
   * `['user_1']` NEVER matches `['user_10']`). Supports semantic/BM25 `query`,
   * metadata `filter`, `limit`, and `offset`.
   */
  async search(namespacePrefix, opts = {}) {
    const prefix = validateNamespace(namespacePrefix, { allowWildcard: true });
    const limit = opts.limit ?? 10;
    const offset = opts.offset ?? 0;
    const filter = opts.filter;
    const query = typeof opts.query === 'string' ? opts.query.trim() : '';

    if (query.length > 0) {
      const fetchK = Math.max(100, (limit + offset) * 4);
      const metaFilter = { [META_STORE]: true };
      for (let i = 0; i < prefix.length; i++) {
        if (prefix[i] !== '*') {
          metaFilter[`_lg.s${i}`] = prefix[i];
        }
      }
      const recallOpts = {
        topK: fetchK,
        visibility: ['public', 'team', 'private'],
        trackAccess: false,
        filter: { metadata: metaFilter },
      };
      if (this.agentId !== undefined) {
        recallOpts.agentId = this.agentId;
      }
      const hits = await this.db.recallText(query, recallOpts);
      const results = [];
      const seenSlots = new Set();
      for (const h of hits) {
        const item = extractItemFromRecord(h);
        if (!item) continue;
        if (this.agentId !== undefined && h.agent !== this.agentId) continue;
        if (!namespaceHasPrefix(item.namespace, prefix)) continue;
        if (!matchesFilter(item.value, filter)) continue;
        const slot = encodeSlotKey(item.namespace, item.key);
        if (seenSlots.has(slot)) continue;
        seenSlots.add(slot);
        results.push({ ...item, score: h.score });
      }
      return results.slice(offset, offset + limit);
    }

    const items = await this._allLiveItems();
    const matched = items
      .filter((item) => namespaceHasPrefix(item.namespace, prefix) && matchesFilter(item.value, filter))
      .sort((a, b) => b.updatedAt.getTime() - a.updatedAt.getTime())
      .map((item) => ({ ...item, score: undefined }));

    return matched.slice(offset, offset + limit);
  }

  /**
   * List distinct namespaces matching optional `prefix`, `suffix`,
   * `matchConditions`, `maxDepth`, `limit`, and `offset`.
   */
  async listNamespaces(opts = {}) {
    const limit = opts.limit ?? 100;
    const offset = opts.offset ?? 0;
    const maxDepth = opts.maxDepth;
    const prefix = opts.prefix ? validateNamespace(opts.prefix, { allowWildcard: true }) : null;
    const suffix = opts.suffix ? validateNamespace(opts.suffix, { allowWildcard: true }) : null;
    const matchConditions = Array.isArray(opts.matchConditions) ? opts.matchConditions : [];

    const items = await this._allLiveItems();
    const unique = new Map();

    for (const item of items) {
      let ns = item.namespace;
      if (prefix && !namespaceHasPrefix(ns, prefix)) continue;
      if (suffix && !namespaceHasSuffix(ns, suffix)) continue;

      let condOk = true;
      for (const cond of matchConditions) {
        if (!cond || !Array.isArray(cond.path)) continue;
        const pathSegs = validateNamespace(cond.path, { allowWildcard: true });
        if (cond.matchType === 'prefix' && !namespaceHasPrefix(ns, pathSegs)) {
          condOk = false;
          break;
        }
        if (cond.matchType === 'suffix' && !namespaceHasSuffix(ns, pathSegs)) {
          condOk = false;
          break;
        }
      }
      if (!condOk) continue;

      if (typeof maxDepth === 'number' && maxDepth >= 0 && ns.length > maxDepth) {
        ns = ns.slice(0, maxDepth);
      }
      const key = JSON.stringify(ns);
      if (!unique.has(key)) {
        unique.set(key, ns);
      }
    }

    const sorted = Array.from(unique.values()).sort((a, b) => {
      const len = Math.min(a.length, b.length);
      for (let i = 0; i < len; i++) {
        if (a[i] < b[i]) return -1;
        if (a[i] > b[i]) return 1;
      }
      return a.length - b.length;
    });

    return sorted.slice(offset, offset + limit);
  }

  /**
   * Execute a batch of LangGraph `BaseStore` operations (`get`, `put`, `search`,
   * `listNamespaces`) sequentially in order.
   */
  async batch(operations) {
    if (!Array.isArray(operations)) {
      throw new TypeError('MnemoStore.batch(operations) expects an array');
    }
    const results = [];
    for (const op of operations) {
      if (!op || typeof op !== 'object') {
        throw new TypeError('Each batch operation must be an object');
      }
      if ('namespacePrefix' in op) {
        results.push(
          await this.search(op.namespacePrefix, {
            query: op.query,
            filter: op.filter,
            limit: op.limit,
            offset: op.offset,
          })
        );
      } else if ('value' in op) {
        await this.put(op.namespace, op.key, op.value, op.index);
        results.push(undefined);
      } else if ('namespace' in op && 'key' in op) {
        results.push(await this.get(op.namespace, op.key));
      } else if ('matchConditions' in op || 'prefix' in op || 'suffix' in op || 'maxDepth' in op) {
        results.push(
          await this.listNamespaces({
            prefix: op.prefix,
            suffix: op.suffix,
            matchConditions: op.matchConditions,
            maxDepth: op.maxDepth,
            limit: op.limit,
            offset: op.offset,
          })
        );
      } else {
        throw new TypeError(`Unrecognized BaseStore batch operation: ${JSON.stringify(op)}`);
      }
    }
    return results;
  }
}

module.exports = {
  MnemoStore,
  encodeSlotKey,
  namespaceHasPrefix,
  namespaceHasSuffix,
};
