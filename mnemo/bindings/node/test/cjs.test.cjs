'use strict';

const { describe, it } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const cjs = require('../index.js');

describe('mnemo-engine CJS & dual-package identity', () => {
  it('works via require() and shares identical class references with ESM (zero dual-package hazard)', async () => {
    const esm = await import('../index.mjs');

    assert.strictEqual(cjs.Mnemo, esm.Mnemo);
    assert.strictEqual(cjs.Database, esm.Database);
    assert.strictEqual(cjs.BrainSet, esm.BrainSet);
    assert.strictEqual(cjs.MnemoError, esm.MnemoError);
    assert.strictEqual(cjs.ReadOnlyError, esm.ReadOnlyError);
    assert.strictEqual(cjs.ClosedError, esm.ClosedError);
    assert.strictEqual(cjs.WrongPassphraseError, esm.WrongPassphraseError);

    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'mnemo-cjs-test-'));
    const dbPath = path.join(dir, 'cjs.mnemo');
    try {
      const db = await cjs.Mnemo.create(dbPath, 'cjs-pw', { dimensions: 3, kdf: 'fast' });
      assert.ok(db instanceof cjs.Mnemo);
      assert.ok(db instanceof esm.Mnemo);

      const id = await db.remember('cjs smoke memory', [0.1, 0.2, 0.9], {
        memoryType: 'semantic',
      });
      await db.flush();
      const hits = await db.recall(new Float32Array([0.1, 0.2, 0.9]), { topK: 3 });
      assert.equal(hits.length, 1);
      assert.equal(hits[0].id, id);
      await db.close();

      // Verify typed error crosses CJS <-> ESM instanceof checks identically.
      const ro = await cjs.Mnemo.open(dbPath, { passphrase: 'cjs-pw', readOnly: true });
      await assert.rejects(
        () => ro.remember('denied', [1, 0, 0]),
        (err) => err instanceof cjs.ReadOnlyError && err instanceof esm.ReadOnlyError
      );
      await ro.close();
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it('loads all 4 integration subpaths via CJS require() and ESM import() with zero dual-package hazard', async () => {
    const cjsVercel = require('../vercel-ai.js');
    const cjsLanggraph = require('../langgraph.js');
    const cjsAgents = require('../agents.js');
    const cjsOpenClaw = require('../openclaw.js');

    const esmVercel = await import('../vercel-ai.mjs');
    const esmLanggraph = await import('../langgraph.mjs');
    const esmAgents = await import('../agents.mjs');
    const esmOpenClaw = await import('../openclaw.mjs');

    assert.strictEqual(cjsVercel.mnemoTools, esmVercel.mnemoTools);
    assert.strictEqual(cjsVercel.mnemoMiddleware, esmVercel.mnemoMiddleware);
    assert.strictEqual(cjsLanggraph.MnemoStore, esmLanggraph.MnemoStore);
    assert.strictEqual(cjsAgents.mnemoToolDefinitions, esmAgents.mnemoToolDefinitions);
    assert.strictEqual(cjsAgents.toOpenAIAgentsTools, esmAgents.toOpenAIAgentsTools);
    assert.strictEqual(cjsAgents.toMastraTools, esmAgents.toMastraTools);
    assert.strictEqual(cjsOpenClaw.default, esmOpenClaw.default);
    assert.strictEqual(cjsOpenClaw.createOpenClawPlugin, esmOpenClaw.createOpenClawPlugin);
  });
});
