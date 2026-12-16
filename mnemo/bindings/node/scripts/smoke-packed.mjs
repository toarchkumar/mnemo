/**
 * Isolated clean-install smoke test for packed `mnemo-engine` +
 * `@emnemo/mnemo-engine-<target>` npm tarballs.
 *
 * Copy this script into a fresh temporary directory outside the repository
 * where both packed tarballs have been installed with `npm install --omit=optional`,
 * then run `node smoke.mjs`.
 */

import assert from 'node:assert/strict';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';

const require = createRequire(import.meta.url);

// 1. ESM imports (root + all 4 official framework subpaths)
const esmRoot = await import('mnemo-engine');
const esmVercel = await import('mnemo-engine/vercel-ai');
const esmLangGraph = await import('mnemo-engine/langgraph');
const esmAgents = await import('mnemo-engine/agents');
const esmOpenClaw = await import('mnemo-engine/openclaw');

// 2. CJS requires (root + all 4 official framework subpaths)
const cjsRoot = require('mnemo-engine');
const cjsVercel = require('mnemo-engine/vercel-ai');
const cjsLangGraph = require('mnemo-engine/langgraph');
const cjsAgents = require('mnemo-engine/agents');
const cjsOpenClaw = require('mnemo-engine/openclaw');

// Zero dual-package hazard: ESM and CJS expose identical class/function references.
assert.strictEqual(esmRoot.Mnemo, cjsRoot.Mnemo);
assert.strictEqual(esmRoot.BrainSet, cjsRoot.BrainSet);
assert.strictEqual(esmVercel.mnemoTools, cjsVercel.mnemoTools);
assert.strictEqual(esmVercel.mnemoMiddleware, cjsVercel.mnemoMiddleware);
assert.strictEqual(esmLangGraph.MnemoStore, cjsLangGraph.MnemoStore);
assert.strictEqual(esmAgents.toOpenAIAgentsTools, cjsAgents.toOpenAIAgentsTools);
assert.strictEqual(esmAgents.toMastraTools, cjsAgents.toMastraTools);
assert.strictEqual(esmOpenClaw.default, cjsOpenClaw.default);
assert.strictEqual(esmOpenClaw.createOpenClawPlugin, cjsOpenClaw.createOpenClawPlugin);
assert.equal(esmOpenClaw.default.id, 'emnemo');
assert.equal(esmOpenClaw.default.kind, 'memory');

// 3. Verify native addon loaded from @emnemo/mnemo-engine-<target> and buildInfo matches.
const info = esmRoot.buildInfo();
console.log('smoke buildInfo:', info);
if (process.env.EXPECTED_VERSION) {
  assert.equal(info.version, process.env.EXPECTED_VERSION);
}
if (process.arch === 'arm64') {
  assert.equal(
    info.aesBackend,
    'armv8 hardware',
    `expected armv8 hardware AES on arm64, got ${info.aesBackend}`
  );
}

function deterministicEmbed(texts) {
  return texts.map((text) => {
    const v = new Float32Array(4);
    for (let i = 0; i < text.length; i++) {
      v[i % 4] += ((text.charCodeAt(i) % 31) + 1) / 31;
    }
    v[0] += 0.5;
    const norm = Math.hypot(v[0], v[1], v[2], v[3]) || 1;
    for (let j = 0; j < 4; j++) v[j] /= norm;
    return v;
  });
}

// 4. End-to-end encrypted create -> remember -> recall -> why -> brief -> adapters -> close.
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'mnemo-packed-smoke-'));
let db;
try {
  const brainPath = path.join(tmp, 'smoke.mnemo');
  db = await esmRoot.Mnemo.create(brainPath, 'packed-smoke-pw', {
    dimensions: 4,
    kdf: 'fast',
  });
  db.setEmbedder(deterministicEmbed, { name: 'smoke-det', dimensions: 4, normalize: true });

  await db.rememberKeyed(
    'decision.smoke',
    'Encrypted single-file npm package works out of the box',
    { confirm: true, refs: ['file:src/smoke.ts'] }
  );
  await db.flush();

  const hits = await db.recallText('encrypted single-file npm', { confirmedOnly: true, topK: 3 });
  assert.ok(hits.some((h) => h.key === 'decision.smoke'));

  const whyRep = await db.why('file:src/smoke.ts');
  assert.equal(whyRep.status, 'known');
  assert.equal(whyRep.facts.length, 1);

  const briefRep = await db.brief({ pr: true });
  assert.ok(briefRep.markdown.includes('decision.smoke'));

  // Adapter checks: Vercel AI SDK, LangGraph.js strict segment boundary, OpenAI Agents JSON invoke.
  const vTools = esmVercel.mnemoTools(db);
  assert.equal('parameters' in vTools.recall, false);
  const vWhy = await vTools.why.execute({ target: 'file:src/smoke.ts' });
  assert.equal(vWhy.status, 'known');
  assert.doesNotThrow(() => JSON.stringify(vWhy));

  const store = new esmLangGraph.MnemoStore(db);
  await store.put(['user_1', 'prefs'], 'theme', { theme: 'dark' });
  await store.put(['user_10', 'prefs'], 'theme', { theme: 'light' });
  const u1 = await store.search(['user_1'], { limit: 10 });
  assert.equal(u1.length, 1);
  assert.equal(u1[0].namespace[0], 'user_1');

  const oaiRecall = esmAgents.toOpenAIAgentsTools(db).find((t) => t.name === 'recall');
  const oaiOut = JSON.parse(await oaiRecall.invoke({}, JSON.stringify({ query: 'encrypted npm' })));
  assert.ok(oaiOut.hits.length >= 1);

  // OpenClaw drop-in plugin contract smoke (manifest + tool registration).
  const ocPlugin = esmOpenClaw.createOpenClawPlugin({ db });
  const ocTools = new Map();
  ocPlugin.register({
    registerTool(factory, meta) {
      ocTools.set(meta.name, factory({}));
    },
  });
  const ocWhy = await ocTools.get('memory_why').execute('smoke-1', { target: 'file:src/smoke.ts' });
  assert.equal(ocWhy.content[0].type, 'text');
  assert.equal(ocWhy.details.status, 'known');

  console.log(`ok: isolated packed npm smoke passed on ${process.platform}-${process.arch} (mnemo-engine ${info.version})`);
} finally {
  if (db) await db.close().catch(() => {});
  fs.rmSync(tmp, { recursive: true, force: true });
}
