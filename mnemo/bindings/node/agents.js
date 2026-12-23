'use strict';

/**
 * Canonical zero-dependency MNemo tool definitions + converters for
 * OpenAI Agents SDK (`@openai/agents`) and Mastra (`@mastra/core`).
 *
 * Zero mandatory runtime dependencies — works with any `Mnemo` (or `BrainSet`
 * for recall/remember/why) handle.
 */

// Reject C0/C1/Bidi control chars (including \r, \n, \t), XML/bracket
// delimiters, and recall banner spoofing in model-supplied keys (`MCP06` /
// `CWE-1427`).
const DISALLOWED_KEY_CONTROL_RE =
  /[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069\u200e\u200f\u061c]/;
const DISALLOWED_KEY_DELIMITER_RE = /[<>[\]]/;
const DISALLOWED_KEY_BANNER_RE = /(?:recalled\s+(?:memory|context)|emnemo-memories)/i;

function validateMemoryKey(rawKey) {
  const key = String(rawKey);
  if (!key.trim()) {
    throw new Error('remember key must not be whitespace-only');
  }
  if (
    DISALLOWED_KEY_CONTROL_RE.test(key) ||
    DISALLOWED_KEY_DELIMITER_RE.test(key) ||
    DISALLOWED_KEY_BANNER_RE.test(key)
  ) {
    throw new Error(
      'remember key contains disallowed characters (control characters, line breaks, XML/bracket delimiters, or recall framing banners are not permitted)'
    );
  }
  return key;
}

const RECALL_SCHEMA = Object.freeze({
  type: 'object',
  properties: {
    query: {
      type: 'string',
      description: 'Natural-language query or topic to recall from encrypted MNemo memory.',
    },
    topK: {
      type: 'integer',
      minimum: 1,
      maximum: 50,
      description: 'Maximum number of hits to return (default 5).',
    },
    maxBytes: {
      type: 'integer',
      minimum: 256,
      description: 'Maximum UTF-8 byte budget for returned memory content.',
    },
    confirmedOnly: {
      type: 'boolean',
      description: 'When true, return only explicitly confirmed [Fact] records.',
    },
    keywords: {
      type: 'string',
      description: 'Optional exact identifiers or keywords for hybrid BM25 recall.',
    },
  },
  required: ['query'],
  additionalProperties: false,
});

const REMEMBER_SCHEMA = Object.freeze({
  type: 'object',
  properties: {
    text: {
      type: 'string',
      description: 'Concise, durable fact or decision to store in encrypted MNemo memory.',
    },
    key: {
      type: 'string',
      description: 'Optional stable key (e.g. "decision.auth") so future updates supersede cleanly.',
    },
    memoryType: {
      type: 'string',
      enum: ['episodic', 'semantic', 'procedural', 'working'],
      description: 'Memory category (default "semantic").',
    },
    refs: {
      type: 'array',
      items: { type: 'string' },
      description: 'Optional artifact refs (e.g. ["file:src/auth.ts", "pr:42"]).',
    },
    confirm: {
      type: 'boolean',
      description: 'When true, immediately confirm this record as an authoritative [Fact].',
    },
    confirmedBy: {
      type: 'string',
      description: 'Optional confirming actor name when confirm is true.',
    },
    visibility: {
      type: 'string',
      enum: ['public', 'team', 'private'],
      description: 'Visibility level (default "team").',
    },
    importance: {
      type: 'number',
      minimum: 0,
      maximum: 1,
      description: 'Relative importance in [0, 1].',
    },
  },
  required: ['text'],
  additionalProperties: false,
});

const WHY_SCHEMA = Object.freeze({
  type: 'object',
  properties: {
    target: {
      type: 'string',
      description: 'File ref ("file:src/auth.ts"), key, ULID, or question to explain decision lineage for.',
    },
    asOf: {
      type: 'integer',
      description: 'Optional unix timestamp (seconds) upper bound for historical lineage.',
    },
    between: {
      type: 'string',
      description: 'Optional inclusive date window ("YYYY-MM-DD..YYYY-MM-DD").',
    },
    budgetBytes: {
      type: 'integer',
      minimum: 256,
      description: 'Maximum rendered byte budget (default 6144).',
    },
    brain: {
      type: 'string',
      description: 'Optional source brain filter when querying a BrainSet.',
    },
  },
  required: ['target'],
  additionalProperties: false,
});

const BRIEF_SCHEMA = Object.freeze({
  type: 'object',
  properties: {
    since: {
      type: 'string',
      description: 'Optional start date ("YYYY-MM-DD") or git revision.',
    },
    refPrefix: {
      type: 'string',
      description: 'Optional artifact ref prefix filter (e.g. "file:src/").',
    },
    pr: {
      type: 'boolean',
      description: 'When true, include Mnemo-Ref commit trailers for PR descriptions.',
    },
    budgetBytes: {
      type: 'integer',
      minimum: 256,
      description: 'Maximum rendered Markdown byte budget (default 8192).',
    },
  },
  additionalProperties: false,
});

const CONFIRM_SCHEMA = Object.freeze({
  type: 'object',
  properties: {
    idOrKey: {
      type: 'string',
      description: 'Memory ULID or live keyed slot name to promote to a confirmed [Fact].',
    },
    refs: {
      type: 'array',
      items: { type: 'string' },
      description: 'Optional artifact refs to attach (e.g. ["file:src/auth.ts", "pr:42"]).',
    },
    confirmedBy: {
      type: 'string',
      description: 'Actor confirming the decision (e.g. "alice" or "agent").',
    },
    confirmedVia: {
      type: 'string',
      enum: ['cli', 'mcp', 'inspect', 'git-commit'],
      description: 'Confirmation channel (default "mcp").',
    },
  },
  required: ['idOrKey'],
  additionalProperties: false,
});

async function maybeFlush(db, autoFlush) {
  if (autoFlush !== false && typeof db.flush === 'function') {
    await db.flush();
  }
}

function jsonReplacer(_key, value) {
  if (typeof value === 'bigint') {
    if (value >= BigInt(Number.MIN_SAFE_INTEGER) && value <= BigInt(Number.MAX_SAFE_INTEGER)) {
      return Number(value);
    }
    return value.toString();
  }
  return value;
}

function sanitizeForJson(value) {
  if (typeof value === 'bigint') {
    return jsonReplacer('', value);
  }
  if (Array.isArray(value)) {
    return value.map(sanitizeForJson);
  }
  if (value && typeof value === 'object' && !(value instanceof Date) && !Buffer.isBuffer(value)) {
    const out = {};
    for (const [k, v] of Object.entries(value)) {
      out[k] = sanitizeForJson(v);
    }
    return out;
  }
  return value;
}

function parseToolInput(input) {
  if (input === null || input === undefined) {
    return {};
  }
  if (typeof input === 'string') {
    const trimmed = input.trim();
    if (!trimmed) {
      return {};
    }
    return JSON.parse(trimmed);
  }
  if (typeof input === 'object') {
    return input;
  }
  throw new TypeError(`Expected JSON string or object tool input, got ${typeof input}`);
}

const ULID_RE = /^[0-9A-HJKMNP-TV-Z]{26}$/i;

function validateOptionalAgentId(raw, optName) {
  if (raw === undefined) {
    return undefined;
  }
  if (typeof raw !== 'string' || raw.trim().length === 0) {
    throw new TypeError(`${optName} must be a non-empty string when provided`);
  }
  return raw.trim();
}

function recordOwnerAgent(rec) {
  if (!rec || typeof rec !== 'object') {
    return undefined;
  }
  if (typeof rec.agent === 'string' && rec.agent.length > 0) {
    return rec.agent;
  }
  if (typeof rec.agentId === 'string' && rec.agentId.length > 0) {
    return rec.agentId;
  }
  return undefined;
}

/**
 * Resolve and verify the exact ULID target for `confirm` when `defaultAgentId`
 * is active, failing closed if the record does not exist or belongs to another
 * agent (`CWE-862` read/write scoping).
 */
async function resolveScopedConfirmTarget(db, idOrKey, defaultAgentId) {
  if (ULID_RE.test(idOrKey)) {
    if (typeof db.get !== 'function') {
      throw new Error(
        'confirm denied: cannot verify record agent ownership in agent-scoped mode (db.get unavailable)'
      );
    }
    let rec;
    try {
      rec = await db.get(idOrKey);
    } catch {
      throw new Error(
        `confirm denied: record '${idOrKey}' not found for scoped agent '${defaultAgentId}'`
      );
    }
    if (recordOwnerAgent(rec) !== defaultAgentId) {
      throw new Error(
        `confirm denied: record '${idOrKey}' does not belong to scoped agent '${defaultAgentId}'`
      );
    }
    return rec.id ?? idOrKey;
  }

  if (typeof db.history !== 'function') {
    throw new Error(
      'confirm denied: cannot verify keyed record ownership in agent-scoped mode (db.history unavailable)'
    );
  }
  const hist = await db.history(idOrKey, defaultAgentId);
  if (!Array.isArray(hist) || hist.length === 0) {
    throw new Error(
      `confirm denied: no live record for key '${idOrKey}' owned by scoped agent '${defaultAgentId}'`
    );
  }
  const live = hist.find(
    (m) =>
      recordOwnerAgent(m) === defaultAgentId &&
      !(m.metadata && m.metadata['_mnemo.superseded_by'])
  );
  if (!live || !live.id) {
    throw new Error(
      `confirm denied: no live record for key '${idOrKey}' owned by scoped agent '${defaultAgentId}'`
    );
  }
  return live.id;
}

/**
 * Build the 5 canonical MNemo tool definitions (`recall`, `remember`, `why`,
 * `brief`, `confirm`) with pure JSON Schema — zero framework runtime deps.
 */
function mnemoToolDefinitions(db, opts = {}) {
  if (!db || typeof db !== 'object') {
    throw new TypeError('mnemoToolDefinitions(db, opts?) requires a Mnemo or BrainSet handle');
  }
  if (opts === null || typeof opts !== 'object') {
    throw new TypeError('mnemoToolDefinitions(db, opts?) expects an options object when provided');
  }

  const autoFlush = opts.autoFlush !== false;
  const defaultTopK = opts.defaultTopK ?? 5;
  const defaultMaxBytes = opts.defaultMaxBytes;
  const defaultConfirmedOnly = opts.defaultConfirmedOnly ?? false;
  const defaultAgentId = validateOptionalAgentId(opts.defaultAgentId, 'opts.defaultAgentId');
  const requireAgentScope = opts.requireAgentScope === true;
  if (requireAgentScope && defaultAgentId === undefined) {
    throw new Error(
      'mnemoToolDefinitions: opts.requireAgentScope is true, so a non-empty opts.defaultAgentId is required'
    );
  }
  const defaultConfirmedVia = opts.confirmedVia ?? 'mcp';

  return [
    {
      name: 'recall',
      description:
        'Search encrypted MNemo memory by natural-language query with optional byte budget, keyword hybrid scoring, and confirmed-only filtering.',
      jsonSchema: RECALL_SCHEMA,
      async execute(input = {}) {
        const query = String(input.query ?? '').trim();
        if (!query) {
          throw new Error('recall requires a non-empty query string');
        }
        // Strictly ignore any model-supplied agentId; enforce caller-configured defaultAgentId.
        const recallOpts = {
          topK: input.topK ?? defaultTopK,
          confirmedOnly: input.confirmedOnly ?? defaultConfirmedOnly,
        };
        if (defaultAgentId !== undefined) {
          recallOpts.agentId = defaultAgentId;
        }
        const maxBytes = input.maxBytes ?? defaultMaxBytes;
        if (maxBytes !== undefined) {
          recallOpts.maxBytes = maxBytes;
        }
        if (input.keywords !== undefined) {
          recallOpts.keywords = input.keywords;
        }
        if (typeof db.recallTextBudgeted === 'function') {
          return sanitizeForJson(await db.recallTextBudgeted(query, recallOpts));
        }
        const hitsOrResult = await db.recallText(query, recallOpts);
        if (Array.isArray(hitsOrResult)) {
          return sanitizeForJson({ hits: hitsOrResult, truncated: false, hint: null });
        }
        return sanitizeForJson(hitsOrResult);
      },
    },
    {
      name: 'remember',
      description:
        'Store a durable fact or decision in encrypted MNemo memory. Pass a key to supersede prior versions cleanly and optional refs/confirm for provenance.',
      jsonSchema: REMEMBER_SCHEMA,
      async execute(input = {}) {
        const text = String(input.text ?? '').trim();
        if (!text) {
          throw new Error('remember requires non-empty text');
        }
        const writeOpts = {
          memoryType: input.memoryType ?? 'semantic',
        };
        if (defaultAgentId !== undefined) {
          writeOpts.agentId = defaultAgentId;
        }
        if (input.importance !== undefined) {
          writeOpts.importance = input.importance;
        }
        if (input.visibility !== undefined) {
          writeOpts.visibility = input.visibility;
        }
        if (Array.isArray(input.refs) && input.refs.length > 0) {
          writeOpts.refs = input.refs;
        }
        if (input.confirm !== undefined) {
          writeOpts.confirm = Boolean(input.confirm);
        }
        if (input.confirmedBy !== undefined) {
          writeOpts.confirmedBy = input.confirmedBy;
        }

        if (input.key !== undefined && input.key !== null && String(input.key).length > 0) {
          const safeKey = validateMemoryKey(input.key);
          if (typeof db.rememberKeyed === 'function') {
            const res = await db.rememberKeyed(safeKey, text, writeOpts);
            await maybeFlush(db, autoFlush);
            return sanitizeForJson(res);
          }
          writeOpts.key = safeKey;
        }
        const res = await db.rememberText(text, writeOpts);
        await maybeFlush(db, autoFlush);
        if (typeof res === 'string') {
          return { id: res, outcome: 'added' };
        }
        return sanitizeForJson(res);
      },
    },
    {
      name: 'why',
      description:
        'Explain the decision provenance and supersession lineage for a file ref, key, ULID, or question. Returns [Unknown] when no confirmed fact exists.',
      jsonSchema: WHY_SCHEMA,
      async execute(input = {}) {
        const target = String(input.target ?? '').trim();
        if (!target) {
          throw new Error('why requires a non-empty target');
        }
        // Strictly ignore any model-supplied agentId; enforce caller-configured defaultAgentId.
        const whyOpts = {};
        if (defaultAgentId !== undefined) whyOpts.agentId = defaultAgentId;
        if (input.asOf !== undefined) whyOpts.asOf = input.asOf;
        if (input.between !== undefined) whyOpts.between = input.between;
        if (input.budgetBytes !== undefined) whyOpts.budgetBytes = input.budgetBytes;
        if (input.brain !== undefined) whyOpts.brain = input.brain;
        return sanitizeForJson(await db.why(target, whyOpts));
      },
    },
    {
      name: 'brief',
      description:
        'Generate a strictly read-only, privacy-safe Markdown decision brief (excluding private records and redacting secrets and home paths).',
      jsonSchema: BRIEF_SCHEMA,
      async execute(input = {}) {
        if (typeof db.brief !== 'function') {
          throw new Error('brief requires a Mnemo handle');
        }
        if (defaultAgentId !== undefined || requireAgentScope) {
          throw new Error(
            'brief is not available in agent-scoped mode (defaultAgentId / requireAgentScope is set) because decision briefs aggregate brain-wide records; use recall or why for agent-scoped provenance'
          );
        }
        const briefOpts = {};
        if (input.since !== undefined) briefOpts.since = input.since;
        if (input.refPrefix !== undefined) briefOpts.refPrefix = input.refPrefix;
        if (input.pr !== undefined) briefOpts.pr = Boolean(input.pr);
        if (input.budgetBytes !== undefined) briefOpts.budgetBytes = input.budgetBytes;
        return sanitizeForJson(await db.brief(briefOpts));
      },
    },
    {
      name: 'confirm',
      description:
        'Promote an [Unconfirmed] or [Hypothesis] memory (by ULID or live key) to an authoritative confirmed [Fact] with optional artifact refs.',
      jsonSchema: CONFIRM_SCHEMA,
      async execute(input = {}) {
        if (typeof db.confirm !== 'function') {
          throw new Error('confirm requires a Mnemo handle');
        }
        const idOrKey = String(input.idOrKey ?? '').trim();
        if (!idOrKey) {
          throw new Error('confirm requires a non-empty idOrKey');
        }
        const targetIdOrKey =
          defaultAgentId !== undefined
            ? await resolveScopedConfirmTarget(db, idOrKey, defaultAgentId)
            : idOrKey;
        const confirmOpts = {
          confirmedVia: input.confirmedVia ?? defaultConfirmedVia,
        };
        if (Array.isArray(input.refs) && input.refs.length > 0) {
          confirmOpts.refs = input.refs;
        }
        if (input.confirmedBy !== undefined) {
          confirmOpts.confirmedBy = input.confirmedBy;
        }
        const mem = await db.confirm(targetIdOrKey, confirmOpts);
        await maybeFlush(db, autoFlush);
        return sanitizeForJson(mem);
      },
    },
  ];
}

/**
 * Convert canonical MNemo tools into `@openai/agents` `FunctionTool` objects
 * (`type: 'function'`, `name`, `description`, `parameters`, `strict: false`,
 * `invoke(runContext, inputJson)`). Zero `@openai/agents` runtime dependency.
 */
function toOpenAIAgentsTools(db, opts = {}) {
  return mnemoToolDefinitions(db, opts).map((def) => ({
    type: 'function',
    name: def.name,
    description: def.description,
    parameters: def.jsonSchema,
    strict: false,
    async invoke(_runContext, inputJson) {
      const parsed = parseToolInput(inputJson);
      const result = await def.execute(parsed);
      return typeof result === 'string' ? result : JSON.stringify(result, jsonReplacer);
    },
  }));
}

/**
 * Convert canonical MNemo tools into Mastra tool objects (`id`, `description`,
 * `inputSchema`, `execute({ context })`). Zero `@mastra/core` runtime dependency.
 */
function toMastraTools(db, opts = {}) {
  const map = {};
  for (const def of mnemoToolDefinitions(db, opts)) {
    map[def.name] = {
      id: def.name,
      description: def.description,
      inputSchema: def.jsonSchema,
      async execute(arg) {
        const input =
          arg && typeof arg === 'object' && Object.prototype.hasOwnProperty.call(arg, 'context')
            ? arg.context
            : arg;
        return def.execute(parseToolInput(input));
      },
    };
  }
  return map;
}

module.exports = {
  mnemoToolDefinitions,
  toOpenAIAgentsTools,
  toMastraTools,
};
