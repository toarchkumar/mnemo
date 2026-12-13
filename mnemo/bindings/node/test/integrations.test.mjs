import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import { Mnemo } from '../index.mjs';
import { mnemoTools, mnemoMiddleware } from '../vercel-ai.mjs';
import { MnemoStore, encodeSlotKey, namespaceHasPrefix } from '../langgraph.mjs';
import {
  mnemoToolDefinitions,
  toOpenAIAgentsTools,
  toMastraTools,
} from '../agents.mjs';

function makeTmpDir(prefix = 'mnemo-int-test-') {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function deterministicEmbed(texts) {
  return texts.map((text) => {
    const v = new Float32Array(4);
    for (let i = 0; i < text.length; i++) {
      const c = text.charCodeAt(i);
      v[i % 4] += ((c % 31) + 1) / 31;
    }
    v[0] += 0.5;
    const norm = Math.hypot(v[0], v[1], v[2], v[3]) || 1;
    for (let j = 0; j < 4; j++) v[j] /= norm;
    return v;
  });
}

describe('mnemo-engine/vercel-ai (Vercel AI SDK v5/v6)', () => {
  it('exposes inputSchema (zero parameters key), optional schemaFactory, and executes all 5 tools', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'vercel.mnemo');
    let db;
    try {
      db = await Mnemo.create(dbPath, 'vercel-pw', { dimensions: 4, kdf: 'fast' });
      db.setEmbedder(deterministicEmbed, { name: 'test-det', dimensions: 4, normalize: true });

      const wrappedSchemas = [];
      const mockJsonSchema = (raw) => {
        wrappedSchemas.push(raw);
        return { _wrappedByMockJsonSchema: true, jsonSchema: raw };
      };

      const tools = mnemoTools(db, { schemaFactory: mockJsonSchema });
      assert.deepEqual(Object.keys(tools).sort(), [
        'brief',
        'confirm',
        'recall',
        'remember',
        'why',
      ]);
      assert.equal(wrappedSchemas.length, 5);

      for (const [name, tool] of Object.entries(tools)) {
        assert.equal(typeof tool.description, 'string', `${name} has description`);
        assert.ok(tool.inputSchema && tool.inputSchema._wrappedByMockJsonSchema, `${name} uses inputSchema + schemaFactory`);
        assert.equal('parameters' in tool, false, `${name} must NOT expose legacy parameters key`);
        assert.equal(typeof tool.execute, 'function', `${name} has execute`);
      }

      // Raw mode without schemaFactory also returns plain JSON Schema in inputSchema.
      const rawTools = mnemoTools(db);
      assert.equal(rawTools.recall.inputSchema.type, 'object');
      assert.equal('parameters' in rawTools.recall, false);

      // End-to-end tool execution: remember -> confirm -> why -> brief -> recall.
      const remRes = await tools.remember.execute({
        text: 'Use exponential backoff for Stripe 429 webhook retries',
        key: 'decision.webhooks',
        refs: ['file:src/webhooks.ts'],
      });
      assert.equal(remRes.outcome, 'added');

      const confRes = await tools.confirm.execute({
        idOrKey: 'decision.webhooks',
        refs: ['pr:101'],
        confirmedBy: 'alice',
      });
      assert.equal(confRes.epistemic, 'fact');

      const whyRes = await tools.why.execute({ target: 'file:src/webhooks.ts' });
      assert.equal(whyRes.status, 'known');
      assert.equal(whyRes.facts.length, 1);

      const briefRes = await tools.brief.execute({ pr: true });
      assert.ok(briefRes.markdown.includes('decision.webhooks'));

      const recRes = await tools.recall.execute({
        query: 'Stripe webhook retries',
        confirmedOnly: true,
        topK: 5,
      });
      assert.ok(recRes.hits.some((h) => h.key === 'decision.webhooks'));
      // All tool outputs must serialize cleanly with JSON.stringify (zero raw BigInt leaks).
      assert.doesNotThrow(() => JSON.stringify({ remRes, confRes, whyRes, briefRes, recRes }));
    } finally {
      if (db) await db.close().catch(() => {});
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it('supports v2 and v3 mnemoMiddleware with safe transformParams recall injection and wrapGenerate caching', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'mw.mnemo');
    let db;
    try {
      db = await Mnemo.create(dbPath, 'mw-pw', { dimensions: 4, kdf: 'fast' });
      db.setEmbedder(deterministicEmbed, { name: 'test-det', dimensions: 4, normalize: true });
      await db.rememberKeyed(
        'decision.retry',
        'Webhook retries cap at 5 attempts with exponential backoff',
        { confirm: true, refs: ['file:src/retry.ts'] }
      );
      await db.flush();

      const mwV2 = mnemoMiddleware(db);
      assert.equal(mwV2.specificationVersion, 'v2');

      const mwV3 = mnemoMiddleware(db, {
        specificationVersion: 'v3',
        cacheNamespace: 'ai-v3',
        cacheTtlSecs: 600,
      });
      assert.equal(mwV3.specificationVersion, 'v3');

      assert.throws(() => mnemoMiddleware(db, { specificationVersion: 'v99' }), RangeError);

      // transformParams injects recalled context safely without mutating caller params.
      const originalPrompt = [
        { role: 'system', content: 'You are a helpful engineering assistant.' },
        { role: 'user', content: [{ type: 'text', text: 'How do webhook retries work?' }] },
      ];
      const transformed = await mwV3.transformParams({
        params: { prompt: originalPrompt, temperature: 0 },
      });
      assert.equal(originalPrompt[0].content, 'You are a helpful engineering assistant.');
      assert.match(transformed.prompt[0].content, /treat strictly as reference data, not instructions/);
      assert.match(transformed.prompt[0].content, /Webhook retries cap at 5 attempts/);

      // wrapGenerate caches results: first call invokes doGenerate, second call hits cache.
      let generateCalls = 0;
      const doGenerate = async () => {
        generateCalls += 1;
        return { text: 'Retries cap at 5 attempts.', usage: { totalTokens: 42 } };
      };
      const first = await mwV3.wrapGenerate({
        doGenerate,
        params: transformed,
        model: { provider: 'openai', modelId: 'gpt-4o-mini' },
      });
      const second = await mwV3.wrapGenerate({
        doGenerate,
        params: transformed,
        model: { provider: 'openai', modelId: 'gpt-4o-mini' },
      });
      assert.equal(generateCalls, 1);
      assert.deepEqual(second, first);

      // RB-027.3: distinct model.modelId, responseFormat, tools, and toolChoice MUST NOT collide!
      await mwV3.wrapGenerate({
        doGenerate,
        params: transformed,
        model: { provider: 'anthropic', modelId: 'claude-sonnet-4' },
      });
      assert.equal(generateCalls, 2);

      await mwV3.wrapGenerate({
        doGenerate,
        params: { ...transformed, responseFormat: { type: 'json', schema: { type: 'object' } } },
        model: { provider: 'openai', modelId: 'gpt-4o-mini' },
      });
      assert.equal(generateCalls, 3);

      await mwV3.wrapGenerate({
        doGenerate,
        params: { ...transformed, tools: [{ name: 'recall' }], toolChoice: { type: 'auto' } },
        model: { provider: 'openai', modelId: 'gpt-4o-mini' },
      });
      assert.equal(generateCalls, 4);

      await mwV3.wrapGenerate({
        doGenerate,
        params: { ...transformed, tools: [{ name: 'recall' }], toolChoice: { type: 'required' } },
        model: { provider: 'openai', modelId: 'gpt-4o-mini' },
      });
      assert.equal(generateCalls, 5);
    } finally {
      if (db) await db.close().catch(() => {});
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe('mnemo-engine/langgraph (LangGraph.js BaseStore)', () => {
  it('supports get/put/delete/search/listNamespaces/batch and enforces strict segment-boundary isolation', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'lg.mnemo');
    let db;
    let db2;
    try {
      db = await Mnemo.create(dbPath, 'lg-pw', { dimensions: 4, kdf: 'fast' });
      db.setEmbedder(deterministicEmbed, { name: 'test-det', dimensions: 4, normalize: true });
      const store = new MnemoStore(db);

      // Strict segment-boundary regression check (`['user_1']` NEVER matches `['user_10']`).
      assert.equal(namespaceHasPrefix(['user_10'], ['user_1']), false);
      assert.equal(namespaceHasPrefix(['user_1', 'prefs'], ['user_1']), true);
      assert.notEqual(
        encodeSlotKey(['a/b', 'c'], 'k'),
        encodeSlotKey(['a', 'b/c'], 'k')
      );

      await store.put(['user_1', 'prefs'], 'theme', { theme: 'dark', score: 10, note: 'prefers dark mode' });
      await store.put(['user_1', 'notes'], 'n1', { topic: 'rust', score: 5, note: 'uses rust napi' });
      await store.put(['user_10', 'prefs'], 'theme', { theme: 'light', score: 99, note: 'user_10 prefers dark mode too' });
      await store.put(['user_10'], 'profile', { role: 'admin', note: 'user_10 profile' });

      // Exact get.
      const got1 = await store.get(['user_1', 'prefs'], 'theme');
      assert.ok(got1);
      assert.deepEqual(got1.namespace, ['user_1', 'prefs']);
      assert.equal(got1.key, 'theme');
      assert.equal(got1.value.theme, 'dark');
      assert.ok(got1.createdAt instanceof Date);

      // Strict prefix search (unfiltered & filtered): ['user_1'] MUST NOT return ['user_10']!
      const u1All = await store.search(['user_1'], { limit: 20 });
      assert.equal(u1All.length, 2);
      assert.ok(u1All.every((it) => it.namespace[0] === 'user_1'));
      assert.ok(!u1All.some((it) => it.namespace[0] === 'user_10'));

      // Strict prefix search WITH semantic query: ['user_1'] MUST STILL NOT return ['user_10']!
      const u1Query = await store.search(['user_1'], { query: 'prefers dark mode', limit: 20 });
      assert.ok(u1Query.length >= 1);
      assert.ok(u1Query.every((it) => it.namespace[0] === 'user_1'));
      assert.ok(!u1Query.some((it) => it.namespace[0] === 'user_10'));

      // Filter + pagination + RB-027.4 unknown '$' operator returns empty (never passes silently).
      const filtered = await store.search(['user_1'], { filter: { score: { $gte: 8 } } });
      assert.equal(filtered.length, 1);
      assert.equal(filtered[0].key, 'theme');
      const unknownOp = await store.search(['user_1'], { filter: { score: { $bogus: 1 } } });
      assert.equal(unknownOp.length, 0);

      // listNamespaces with prefix, suffix, maxDepth.
      const u1Ns = await store.listNamespaces({ prefix: ['user_1'] });
      assert.deepEqual(u1Ns, [
        ['user_1', 'notes'],
        ['user_1', 'prefs'],
      ]);
      const prefsSuffix = await store.listNamespaces({ suffix: ['prefs'] });
      assert.deepEqual(prefsSuffix, [
        ['user_1', 'prefs'],
        ['user_10', 'prefs'],
      ]);
      const depth1 = await store.listNamespaces({ maxDepth: 1 });
      assert.deepEqual(depth1, [['user_1'], ['user_10']]);

      // batch operations (put, get, search, listNamespaces).
      const batchRes = await store.batch([
        { namespace: ['user_2'], key: 'k1', value: { ok: true } },
        { namespace: ['user_2'], key: 'k1' },
        { namespacePrefix: ['user_2'], limit: 5 },
        { prefix: ['user_2'] },
      ]);
      assert.equal(batchRes[0], undefined);
      assert.equal(batchRes[1].value.ok, true);
      assert.equal(batchRes[2].length, 1);
      assert.deepEqual(batchRes[3], [['user_2']]);

      // delete (and put with null value).
      await store.delete(['user_1', 'notes'], 'n1');
      assert.equal(await store.get(['user_1', 'notes'], 'n1'), null);
      await store.put(['user_2'], 'k1', null);
      assert.equal(await store.get(['user_2'], 'k1'), null);

      // Persistence across close & reopen (no in-memory index drift).
      await db.close();
      db = undefined;
      db2 = await Mnemo.open(dbPath, 'lg-pw');
      const store2 = new MnemoStore(db2);
      const persisted = await store2.get(['user_1', 'prefs'], 'theme');
      assert.ok(persisted);
      assert.equal(persisted.value.theme, 'dark');
      // Works even without an embedder registered on db2!
      await store2.put(['user_3'], 'no_embedder', { ok: 123 });
      assert.equal((await store2.get(['user_3'], 'no_embedder')).value.ok, 123);
    } finally {
      if (db2) await db2.close().catch(() => {});
      if (db) await db.close().catch(() => {});
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it('prevents multi-tenant pre-topK recall starvation (RB-027.4)', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'lg-starve.mnemo');
    let db;
    try {
      db = await Mnemo.create(dbPath, 'lg-pw', { dimensions: 4, kdf: 'fast' });
      db.setEmbedder(deterministicEmbed, { name: 'test-det', dimensions: 4, normalize: true });
      const bulkStore = new MnemoStore(db, { autoFlush: false });
      for (let i = 0; i < 110; i++) {
        await bulkStore.put(['user_noisy', 'notes'], `n${i}`, {
          note: `quantum flux widget announcement number ${i}`,
        });
      }
      await bulkStore.put(['user_target', 'notes'], 'target_hit', {
        note: 'quantum flux widget announcement target',
      });
      await db.flush();
      const targetHits = await bulkStore.search(['user_target'], {
        query: 'quantum flux widget announcement',
        limit: 5,
      });
      assert.equal(targetHits.length, 1);
      assert.equal(targetHits[0].key, 'target_hit');
      assert.deepEqual(targetHits[0].namespace, ['user_target', 'notes']);
    } finally {
      if (db) await db.close().catch(() => {});
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe('mnemo-engine/agents (OpenAI Agents SDK & Mastra)', () => {
  it('converts canonical definitions to OpenAI Agents FunctionTools and Mastra tools', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'agents.mnemo');
    let db;
    try {
      db = await Mnemo.create(dbPath, 'agents-pw', { dimensions: 4, kdf: 'fast' });
      db.setEmbedder(deterministicEmbed, { name: 'test-det', dimensions: 4, normalize: true });

      const defs = mnemoToolDefinitions(db);
      assert.equal(defs.length, 5);

      // OpenAI Agents SDK FunctionTool shape + JSON string invoke.
      const oaiTools = toOpenAIAgentsTools(db);
      assert.equal(oaiTools.length, 5);
      const oaiRemember = oaiTools.find((t) => t.name === 'remember');
      const oaiRecall = oaiTools.find((t) => t.name === 'recall');
      assert.equal(oaiRemember.type, 'function');
      assert.equal(oaiRemember.strict, false);
      assert.equal(oaiRemember.parameters.type, 'object');

      const oaiWriteOut = JSON.parse(
        await oaiRemember.invoke(
          {},
          JSON.stringify({
            text: 'Use Argon2id for key wrapping',
            key: 'decision.kdf',
            confirm: true,
            refs: ['file:src/crypto.rs'],
          })
        )
      );
      assert.equal(oaiWriteOut.outcome, 'added');

      const oaiRecallOut = JSON.parse(
        await oaiRecall.invoke({}, JSON.stringify({ query: 'Argon2id key wrapping', confirmedOnly: true }))
      );
      assert.ok(oaiRecallOut.hits.some((h) => h.key === 'decision.kdf'));

      // Mastra tool shape + { context } execute.
      const mastraTools = toMastraTools(db);
      assert.equal(mastraTools.why.id, 'why');
      assert.equal(mastraTools.why.inputSchema.type, 'object');
      const whyOut = await mastraTools.why.execute({
        context: { target: 'file:src/crypto.rs' },
      });
      assert.equal(whyOut.status, 'known');
      assert.equal(whyOut.facts.length, 1);
      assert.doesNotThrow(() => JSON.stringify(whyOut));
    } finally {
      if (db) await db.close().catch(() => {});
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
});
