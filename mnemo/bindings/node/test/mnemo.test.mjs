import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import pkg, {
  Mnemo,
  Database,
  BrainSet,
  buildInfo,
  generateKey,
  builtinEmbedderInfo,
  compactFile,
  MnemoError,
  WrongPassphraseError,
  ReadOnlyError,
  ClosedError,
  UnsupportedError,
  NotFoundError,
  InvalidArgumentError,
} from '../index.mjs';

function makeTmpDir(prefix = 'mnemo-node-test-') {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

/** Deterministic 4-dim unit-normalized hash embedder for offline tests. */
function deterministicEmbed(texts) {
  return texts.map((text) => {
    const v = new Float32Array(4);
    for (let i = 0; i < text.length; i++) {
      const c = text.charCodeAt(i);
      v[i % 4] += ((c % 31) + 1) / 31;
    }
    // Guarantee non-zero vector.
    v[0] += 0.5;
    const norm = Math.hypot(v[0], v[1], v[2], v[3]) || 1;
    for (let j = 0; j < 4; j++) v[j] /= norm;
    return v;
  });
}

describe('mnemo-engine NAPI-RS v3 core', () => {
  it('exposes buildInfo, generateKey, builtinEmbedderInfo, and Database alias', () => {
    assert.strictEqual(Database, Mnemo);
    const bi = buildInfo();
    assert.equal(typeof bi.version, 'string');
    assert.ok(bi.version.length > 0);
    assert.equal(typeof bi.target, 'string');
    assert.equal(typeof bi.aesBackend, 'string');

    const key = generateKey();
    assert.ok(Buffer.isBuffer(key));
    assert.equal(key.length, 32);

    const embInfo = builtinEmbedderInfo();
    assert.equal(typeof embInfo.available, 'boolean');
    assert.equal(typeof embInfo.installed, 'boolean');
  });

  it('formats actionable error for Alpine/musl and unsupported platforms', () => {
    const muslErr = pkg._formatUnsupportedPlatformError({
      target: 'linux-x64-musl',
      pkg: null,
      musl: true,
    });
    assert.ok(muslErr instanceof UnsupportedError);
    assert.ok(muslErr instanceof MnemoError);
    assert.match(muslErr.message, /node:22-slim/i);
    assert.match(muslErr.message, /glibc/i);
    assert.match(muslErr.message, /cargo build/i);

    const otherErr = pkg._formatUnsupportedPlatformError({
      target: 'freebsd-x64',
      pkg: null,
      musl: false,
    });
    assert.ok(otherErr instanceof UnsupportedError);
    assert.match(otherErr.message, /darwin-arm64/);
    assert.match(otherErr.message, /MNEMO_NATIVE_PATH/);
  });

  it('handles async CRUD, Float32Array + number[], update, history, snapshots, restore, verify, compact', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'core.mnemo');
    try {
      const db = await Mnemo.create(dbPath, 'test-passphrase-1', {
        dimensions: 4,
        kdf: 'fast',
      });

      // Float32Array zero-copy view input.
      const vecA = new Float32Array([1, 0, 0, 0]);
      const id1 = await db.remember('Stripe webhook backoff uses exponential retry', vecA, {
        memoryType: 'semantic',
        importance: 0.9,
        agentId: 'worker-a',
        sessionId: 'sess-1',
        metadata: { area: 'billing', priority: 10 },
      });
      assert.equal(typeof id1, 'string');

      // Plain number[] input.
      const id2 = await db.remember('Postgres pool max connections is 32', [0, 1, 0, 0], {
        memoryType: 'procedural',
        importance: 0.7,
        metadata: { area: 'db', priority: 5 },
      });
      await db.flush();

      const snaps1 = await db.snapshots();
      assert.ok(snaps1.length >= 1);
      const snapAfterTwo = snaps1[snaps1.length - 1];

      // Fetch returns Float32Array vector.
      const got = await db.get(id1);
      assert.equal(got.id, id1);
      assert.equal(got.content, 'Stripe webhook backoff uses exponential retry');
      assert.ok(got.vector instanceof Float32Array);
      assert.equal(got.vector.length, 4);
      assert.equal(got.metadata.area, 'billing');

      // Filtered recall with Float32Array.
      const hits = await db.recall(new Float32Array([1, 0, 0, 0]), {
        topK: 5,
        filter: { sessionId: 'sess-1', metadata: { area: 'billing', priority: { $gte: 8 } } },
      });
      assert.equal(hits.length, 1);
      assert.equal(hits[0].id, id1);

      // Keyed upsert + superseding + history.
      const k1 = await db.rememberKeyed(
        'decision.retry',
        'Retry v1: linear 500ms',
        { memoryType: 'semantic' },
        new Float32Array([0.8, 0.2, 0, 0])
      );
      assert.equal(k1.outcome, 'added');
      const k2 = await db.rememberKeyed(
        'decision.retry',
        'Retry v2: exponential with jitter',
        { memoryType: 'semantic' },
        new Float32Array([0.8, 0.2, 0, 0])
      );
      assert.equal(k2.outcome, 'superseded');
      const hist = await db.history('decision.retry');
      assert.equal(hist.length, 2);

      // Update + delete/forget.
      const updOutcome = await db.update(id2, {
        importance: 0.95,
        metadataSet: { reviewed: true },
      });
      assert.equal(updOutcome, 'updated');
      await db.forget(id2);
      await db.flush();

      await assert.rejects(() => db.get(id2), (err) => {
        assert.ok(err instanceof NotFoundError);
        return true;
      });

      // Verify + stats + about.
      const verifyRep = await db.verify();
      assert.equal(verifyRep.ok, true);
      assert.ok(verifyRep.records >= 2);
      const st = await db.stats();
      assert.equal(st.dimensions, 4);
      assert.equal(st.encrypted, true);
      const aboutRecs = await db.about();
      assert.ok(Array.isArray(aboutRecs));

      // Point-in-time restore.
      const restored = await db.restore(snapAfterTwo.txnId);
      assert.equal(restored.memoryCount, snapAfterTwo.memoryCount);
      const revived = await db.get(id2);
      assert.equal(revived.id, id2);

      // Compact open handle.
      const compactRep = await db.compact();
      assert.ok(compactRep.after >= 2);

      // Close is idempotent; post-close rejects with ClosedError.
      await db.close();
      await db.close();
      await assert.rejects(() => db.stats(), (err) => {
        assert.ok(err instanceof ClosedError);
        assert.ok(err instanceof MnemoError);
        return true;
      });

      // Standalone compactFile on closed file.
      const standaloneCompact = await compactFile(dbPath, 'test-passphrase-1');
      assert.ok(standaloneCompact.after >= 2);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it('serializes concurrent Promise.all operations safely and never leaks passphrases in errors', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'concurrent.mnemo');
    const secretPass = 'super-secret-passphrase-XYZ-987654';
    const wrongPass = 'wrong-attempt-secret-ABC-123456';
    try {
      const db = await Mnemo.create(dbPath, secretPass, { dimensions: 4, kdf: 'fast' });

      // 20 concurrent writes via Promise.all.
      const writePromises = [];
      for (let i = 0; i < 20; i++) {
        const v = new Float32Array([i + 1, 0.5, 0.25, 0.1]);
        writePromises.push(db.remember(`concurrent item ${i}`, v, { memoryType: 'episodic' }));
      }
      const ids = await Promise.all(writePromises);
      assert.equal(ids.length, 20);
      await db.flush();

      // 20 concurrent reads via Promise.all.
      const reads = await Promise.all(ids.map((id) => db.get(id)));
      assert.equal(reads.length, 20);
      assert.equal(await db.len(), 20);
      await db.close();

      // Wrong passphrase must throw WrongPassphraseError and NEVER echo either passphrase.
      await assert.rejects(
        () => Mnemo.open(dbPath, wrongPass),
        (err) => {
          assert.ok(err instanceof WrongPassphraseError);
          assert.ok(err instanceof MnemoError);
          assert.equal(err.code, 'MNEMO_WRONG_PASSPHRASE');
          assert.ok(!err.message.includes(wrongPass), 'wrong passphrase leaked in error');
          assert.ok(!err.message.includes(secretPass), 'real passphrase leaked in error');
          return true;
        }
      );

      // Raw 32-byte key support.
      const keyPath = path.join(dir, 'rawkey.mnemo');
      const rawKey = generateKey();
      const kdb = await Mnemo.create(keyPath, '', { dimensions: 4, kdf: 'fast', key: rawKey });
      await kdb.remember('key-encrypted note', new Float32Array([1, 2, 3, 4]));
      await kdb.close();

      const kdb2 = await Mnemo.open(keyPath, { key: rawKey, readOnly: true });
      assert.equal(await kdb2.len(), 1);
      await assert.rejects(
        () => kdb2.remember('should fail', new Float32Array([1, 0, 0, 0])),
        (err) => err instanceof ReadOnlyError
      );
      await kdb2.close();
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it('supports Symbol.asyncDispose, Symbol.dispose, and *Sync escape hatches', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'dispose.mnemo');
    try {
      const db = await Mnemo.create(dbPath, 'dispose-pw', { dimensions: 4, kdf: 'fast' });
      const id = await db.remember('sync-readable fact', new Float32Array([1, 0, 0, 0]));
      await db.cachePut('ns1', 'k1', 'cached-payload', { contentType: 'text' });
      await db.flush();

      // Invoke Symbol.asyncDispose explicitly (releases lock deterministically).
      assert.equal(typeof db[Symbol.asyncDispose], 'function');
      await db[Symbol.asyncDispose]();

      // Reopen synchronously via openSync — succeeds immediately because lock was released.
      const syncDb = Mnemo.openSync(dbPath, 'dispose-pw');
      const got = syncDb.getSync(id);
      assert.equal(got.content, 'sync-readable fact');

      const hits = syncDb.recallSync(new Float32Array([1, 0, 0, 0]), { topK: 3 });
      assert.equal(hits.length, 1);
      assert.equal(hits[0].id, id);

      const cached = syncDb.cacheGetSync('ns1', 'k1');
      assert.ok(cached);
      assert.equal(cached.value.toString('utf8'), 'cached-payload');

      // Invoke Symbol.dispose explicitly.
      assert.equal(typeof syncDb[Symbol.dispose], 'function');
      syncDb[Symbol.dispose]();

      assert.throws(() => syncDb.getSync(id), (err) => err instanceof ClosedError);

      // Reopen again to confirm lock was released by Symbol.dispose.
      const reopened = await Mnemo.open(dbPath, 'dispose-pw');
      assert.equal(await reopened.len(), 1);
      await reopened.close();
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it('enforces Decision Provenance (confirm, confirmedOnly, why, brief) with privacy & redaction', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'provenance.mnemo');
    try {
      const db = await Mnemo.create(dbPath, 'prov-pw', { dimensions: 4, kdf: 'fast' });
      db.setEmbedder(deterministicEmbed, { name: 'test-det', dimensions: 4, normalize: true });

      // Write an unconfirmed keyed decision first (v1), then supersede (v2) with a secret + home path.
      const v1 = await db.rememberKeyed(
        'decision.webhooks',
        'v1: retry webhooks 3 times synchronously',
        { memoryType: 'semantic', refs: ['file:src/webhooks.rs'] }
      );
      const v2 = await db.rememberKeyed(
        'decision.webhooks',
        'v2: async jittered retry for Stripe 429; avoid key sk-live-1234567890abcdef1234567890abcdef and path /Users/alice/secret/repo',
        { memoryType: 'semantic', refs: ['file:src/webhooks.rs'] }
      );
      assert.equal(v1.outcome, 'added');
      assert.equal(v2.outcome, 'superseded');

      // Write a private record referencing the same file — MUST NEVER appear in why() or brief().
      await db.rememberKeyed(
        'private.note',
        'TOP SECRET private note about src/webhooks.rs',
        {
          memoryType: 'semantic',
          visibility: 'private',
          refs: ['file:src/webhooks.rs'],
          confirm: true,
        }
      );
      await db.flush();

      // Before confirmation, confirmedOnly recall returns 0 hits with actionable hint.
      const beforeConfirmed = await db.recallTextBudgeted('webhooks retry', {
        confirmedOnly: true,
      });
      assert.equal(beforeConfirmed.hits.length, 0);
      assert.ok(beforeConfirmed.hint && beforeConfirmed.hint.includes('confirm'));

      // Confirm v2.
      const confirmed = await db.confirm('decision.webhooks', {
        refs: ['pr:42'],
        confirmedBy: 'alice',
        confirmedVia: 'cli',
      });
      assert.equal(confirmed.epistemic, 'fact');
      assert.ok(confirmed.refs.includes('pr:42'));
      await db.flush();

      // Now confirmedOnly recall finds v2.
      const afterConfirmed = await db.recallText('webhooks retry', {
        confirmedOnly: true,
        topK: 5,
      });
      assert.ok(afterConfirmed.some((h) => h.key === 'decision.webhooks'));
      assert.ok(!afterConfirmed.some((h) => h.key === 'private.note'));

      // why() for known target: returns [Fact], lineage history, redacts secrets/home paths, excludes private!
      const whyKnown = await db.why('file:src/webhooks.rs', { budgetBytes: 4096 });
      assert.equal(whyKnown.status, 'known');
      assert.equal(whyKnown.facts.length, 1);
      assert.ok(whyKnown.history.length >= 1, 'superseded v1 should appear in lineage history');
      assert.ok(!whyKnown.rendered.includes('TOP SECRET private note'));
      assert.ok(!whyKnown.rendered.includes('sk-live-1234567890abcdef1234567890abcdef'));
      assert.ok(!whyKnown.rendered.includes('/Users/alice/'));
      assert.ok(!whyKnown.facts[0].content.includes('sk-live-1234567890abcdef1234567890abcdef'));
      assert.ok(!whyKnown.facts[0].content.includes('/Users/alice/'));

      // why() for unknown target: strict [Unknown] gate!
      const whyUnknown = await db.why('file:src/nonexistent_billing.rs');
      assert.equal(whyUnknown.status, 'unknown');
      assert.equal(whyUnknown.statusBadge, '[Unknown]');
      assert.equal(whyUnknown.facts.length, 0);

      // brief(): excludes private, redacts secrets + home paths, produces PR trailers!
      const briefRep = await db.brief({ pr: true, budgetBytes: 4096 });
      assert.ok(briefRep.facts.length >= 1);
      assert.ok(briefRep.prTrailers.some((t) => t.includes('Mnemo-Ref: decision.webhooks')));
      assert.ok(!briefRep.markdown.includes('TOP SECRET private note'));
      assert.ok(!briefRep.markdown.includes('sk-live-1234567890abcdef1234567890abcdef'));
      assert.ok(!briefRep.markdown.includes('/Users/alice/'));

      await db.close();
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it('supports Threads, Essence, Result Cache, and async custom JS embedder', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'features.mnemo');
    try {
      const db = await Mnemo.create(dbPath, 'feat-pw', { dimensions: 4, kdf: 'fast' });

      // Async Promise-returning JS embedder!
      let embedCalls = 0;
      db.setEmbedder(
        async (texts) => {
          embedCalls += 1;
          await new Promise((r) => setTimeout(r, 5));
          return deterministicEmbed(texts);
        },
        { name: 'async-js-embedder', dimensions: 4, normalize: true }
      );

      // Threads.
      const ingest = await db.threadAppend('thread-demo', [
        { turnId: 't1', role: 'user', content: 'Let us configure cache eviction to LRU.' },
        { turnId: 't2', role: 'assistant', content: 'Configured LRU cache eviction for namespace llm.' },
      ]);
      assert.equal(ingest.addedRecords, 2);
      assert.ok(embedCalls >= 1);
      await db.flush();

      const threads = await db.threadList(10);
      assert.equal(threads.length, 1);
      assert.equal(threads[0].threadId, 'thread-demo');

      const tHits = await db.threadSearch('LRU eviction', { threadId: 'thread-demo', topK: 5 });
      assert.ok(tHits.length >= 1);

      const tRead = await db.threadRead('thread-demo', { fromSeq: 0, maxBytes: 4096 });
      assert.equal(tRead.returnedTurns, 2);

      // Essence.
      const essId = await db.essenceAdd({
        project: true,
        section: 'open',
        text: 'Verify Windows NAPI CI runner',
      });
      await db.essenceUpdate(essId, { text: 'Verify 3-OS NAPI CI runners' });
      const renderedOpen = await db.essenceRender({ project: true, withIds: true });
      assert.match(renderedOpen, /Verify 3-OS NAPI CI runners/);
      const resOut = await db.essenceResolve(essId);
      assert.ok(['updated', 'superseded', 'unchanged'].includes(resOut));

      // Result cache (exact + semantic).
      await db.cachePut('llm', 'prompt-1', Buffer.from('{"answer":42}'), {
        contentType: 'application/json',
        ttlSecs: 3600,
      });
      const exactHit = await db.cacheGet('llm', 'prompt-1');
      assert.ok(exactHit);
      assert.equal(exactHit.value.toString('utf8'), '{"answer":42}');
      assert.equal(exactHit.contentType, 'application/json');

      await db.cachePutSemantic(
        'llm-sem',
        'q1',
        new Float32Array([1, 0, 0, 0]),
        'semantic-cached-answer',
        { model: 'test-model', contentType: 'text' }
      );
      const semHit = await db.cacheGetSemantic(
        'llm-sem',
        new Float32Array([0.99, 0.01, 0, 0]),
        { model: 'test-model', threshold: 0.95 }
      );
      assert.ok(semHit);
      assert.equal(semHit.value.toString('utf8'), 'semantic-cached-answer');
      assert.ok(typeof semHit.similarity === 'number' && semHit.similarity >= 0.95);

      const cStats = await db.cacheStats();
      assert.ok(cStats.entries >= 2);
      assert.ok(cStats.hits >= 2);

      await db.close();
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it('supports BrainSet (:ro refusal, :rw write, federated recallText, why, status, unbound primary)', async () => {
    const dir = makeTmpDir();
    const primaryPath = path.join(dir, 'primary.mnemo');
    const roPath = path.join(dir, 'team_ro.mnemo');
    const rwPath = path.join(dir, 'personal_rw.mnemo');
    try {
      // Seed 3 brains.
      for (const [p, pw, content, key, ref] of [
        [primaryPath, 'p-pw', 'Primary auth uses OAuth2 PKCE', 'decision.auth', 'file:src/auth.rs'],
        [roPath, 'ro-pw', 'Team standard requires TLS 1.3 everywhere', 'standard.tls', 'file:src/tls.rs'],
        [rwPath, 'rw-pw', 'Personal preference: verbose error messages', 'pref.errors', 'file:src/errors.rs'],
      ]) {
        const db = await Mnemo.create(p, pw, { dimensions: 4, kdf: 'fast' });
        db.setEmbedder(deterministicEmbed, { name: 'test-det', dimensions: 4, normalize: true });
        await db.rememberKeyed(key, content, {
          memoryType: 'semantic',
          refs: [ref],
          confirm: true,
        });
        await db.close();
      }

      // Open BrainSet with primary + :ro + :rw attached brains.
      const bs = await BrainSet.open(primaryPath, { passphrase: 'p-pw' });
      bs.setEmbedder(deterministicEmbed, { name: 'test-det', dimensions: 4, normalize: true });
      await bs.attach('team', roPath, { mode: 'ro', passphrase: 'ro-pw' });
      await bs.attach('personal', rwPath, { mode: 'rw', passphrase: 'rw-pw' });

      // Status reflects primary + both attached brains.
      const st = await bs.status();
      assert.equal(st.primary.bound, true);
      assert.equal(st.primary.healthy, true);
      assert.equal(st.attached.length, 2);
      assert.ok(st.attached.every((b) => b.healthy));

      // Federated recallText finds hits across primary + attached.
      const fed = await bs.recallText('TLS OAuth2 PKCE errors', { topK: 10 });
      assert.ok(fed.hits.length >= 2);
      const brainsSeen = new Set(fed.hits.map((h) => h.brain));
      assert.ok(brainsSeen.has('primary'));

      // :ro write MUST throw typed ReadOnlyError!
      await assert.rejects(
        () => bs.rememberText('should fail on ro', { brain: 'team' }),
        (err) => {
          assert.ok(err instanceof ReadOnlyError);
          assert.ok(err instanceof MnemoError);
          assert.equal(err.code, 'MNEMO_READ_ONLY');
          return true;
        }
      );

      // :rw explicit write succeeds!
      const rwWrite = await bs.rememberText('New personal note stored via BrainSet', {
        brain: 'personal',
        key: 'pref.new',
        confirm: true,
        refs: ['file:src/personal.rs'],
      });
      assert.equal(rwWrite.outcome, 'added');

      // Federated why() across primary + attached brains.
      const whyFed = await bs.why('file:src/tls.rs');
      assert.equal(whyFed.federated, true);
      assert.equal(whyFed.facts.length, 1);
      assert.equal(whyFed.facts[0].brain, 'team');

      await bs.close();

      // Unbound primary BrainSet (both async open(null) and sync new BrainSet(null)).
      const unbound = new BrainSet(null);
      await unbound.attach('team', roPath, { mode: 'ro', passphrase: 'ro-pw' });
      const ust = await unbound.status();
      assert.equal(ust.primary.bound, false);
      assert.equal(ust.attached.length, 1);
      assert.equal(ust.attached[0].healthy, true);

      const uFed = await unbound.recallText('TLS 1.3', { topK: 5 });
      assert.ok(uFed.hits.some((h) => h.brain === 'team'));
      await unbound[Symbol.asyncDispose]();

      // RB-027.5: BrainSet.open(path, passphraseString) and new BrainSet(path, passphraseString).
      const bsStr = await BrainSet.open(primaryPath, 'p-pw');
      assert.equal((await bsStr.status()).primary.healthy, true);
      await bsStr.close();
      const bsNewStr = new BrainSet(primaryPath, 'p-pw');
      assert.equal((await bsNewStr.status()).primary.healthy, true);
      await bsNewStr.close();
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it('enforces RB-027.1 keyed confirm idempotency and rejects conflicting hypothesis + confirm', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'rb0271.mnemo');
    let db;
    let bs;
    try {
      db = await Mnemo.create(dbPath, 'pw-271', { dimensions: 4, kdf: 'fast' });
      db.setEmbedder(deterministicEmbed, { name: 'test-det', dimensions: 4, normalize: true });

      // Conflicting { epistemic: 'hypothesis', confirm: true } MUST throw InvalidArgumentError.
      for (const fn of [
        async () => await db.remember('bad', [1, 0, 0, 0], { epistemic: 'hypothesis', confirm: true }),
        async () => await db.rememberText('bad', { epistemic: 'hypothesis', confirm: true }),
        async () => await db.rememberKeyed('k.bad', 'bad', { epistemic: 'hypothesis', confirm: true }),
      ]) {
        await assert.rejects(fn, (err) => {
          assert.ok(err instanceof InvalidArgumentError);
          assert.equal(err.code, 'MNEMO_INVALID_ARGUMENT');
          return true;
        });
      }

      // Repeated keyed remember(confirm: true) MUST be an idempotent no-op.
      const r1 = await db.rememberKeyed('decision.idem', 'Use single-fsync WAL commits', {
        confirm: true,
        refs: ['file:src/wal.rs'],
        confirmedBy: 'alice',
      });
      assert.equal(r1.outcome, 'added');
      const m1 = await db.get(r1.id);
      const t1 = m1.metadata['_mnemo.confirmed_at'];
      assert.ok(t1 !== undefined && t1 !== null);

      const r2 = await db.rememberKeyed('decision.idem', 'Use single-fsync WAL commits', {
        confirm: true,
        refs: ['file:src/wal.rs'],
        confirmedBy: 'alice',
      });
      assert.equal(r2.outcome, 'unchanged');
      assert.equal(r2.id, r1.id);
      const m2 = await db.get(r2.id);
      assert.equal(m2.metadata['_mnemo.confirmed_at'], t1);

      await db.flush();
      await db.close();
      db = undefined;

      // Same idempotency & conflict check on BrainSet.rememberText.
      bs = await BrainSet.open(dbPath, 'pw-271');
      bs.setEmbedder(deterministicEmbed, { name: 'test-det', dimensions: 4, normalize: true });
      await assert.rejects(
        async () => await bs.rememberText('bad', { key: 'k.bad', epistemic: 'hypothesis', confirm: true }),
        (err) => err instanceof InvalidArgumentError
      );
      const br = await bs.rememberText('Use single-fsync WAL commits', {
        key: 'decision.idem',
        confirm: true,
        refs: ['file:src/wal.rs'],
        confirmedBy: 'alice',
      });
      assert.equal(br.outcome, 'unchanged');
      assert.equal(br.id, r1.id);
    } finally {
      if (bs) await bs.close().catch(() => {});
      if (db) await db.close().catch(() => {});
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it('prevents RB-027.2 libuv threadpool deadlock under 8-way async JS embedder I/O and recovers compact() handle on error', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'rb0272.mnemo');
    const probeFile = path.join(dir, 'probe.txt');
    fs.writeFileSync(probeFile, 'ok');
    let db;
    try {
      db = await Mnemo.create(dbPath, 'pw-272', { dimensions: 4, kdf: 'fast' });
      // Async JS embedder performing libuv fs.promises I/O + setImmediate on every call.
      db.setEmbedder(
        async (texts) => {
          await fs.promises.readFile(probeFile, 'utf8');
          await new Promise((resolve) => setImmediate(resolve));
          return deterministicEmbed(texts);
        },
        { name: 'test-async-io', dimensions: 4, normalize: true }
      );

      // 8-way Promise.all exceeds default UV_THREADPOOL_SIZE=4 — must complete without deadlock.
      const writes = await Promise.all(
        Array.from({ length: 8 }, (_, i) =>
          db.rememberKeyed(`k.par.${i}`, `parallel async io fact ${i}`)
        )
      );
      assert.equal(writes.length, 8);
      const recalls = await Promise.all(
        Array.from({ length: 8 }, (_, i) => db.recallText(`parallel async io fact ${i}`, { topK: 2 }))
      );
      assert.equal(recalls.length, 8);
      assert.ok(recalls.every((hits) => hits.length >= 1));
      await db.flush();

      // compact() error recovery: make parent dir read-only on Unix (non-root) so compact_file
      // cannot create its sibling temp file; db.compact() must reject AND keep db usable.
      if (process.platform !== 'win32' && typeof process.getuid === 'function' && process.getuid() !== 0) {
        fs.chmodSync(dir, 0o555);
        try {
          await assert.rejects(() => db.compact());
          // Handle must still be open and readable/writable (not ClosedError).
          const count = await db.len();
          assert.equal(count, 8);
          const got = await db.get(writes[0].id);
          assert.equal(got.content, 'parallel async io fact 0');
        } finally {
          fs.chmodSync(dir, 0o755);
        }
      }
    } finally {
      fs.chmodSync(dir, 0o755);
      if (db) await db.close().catch(() => {});
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it('supports v0.28.0 commitDeltas, pinned invariants, and read-only policy inspection', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'v0280.mnemo');
    let db;
    try {
      db = await Mnemo.create(dbPath, 'pw-280', { dimensions: 4, kdf: 'fast' });
      db.setEmbedder(deterministicEmbed, { name: 'test-det', dimensions: 4, normalize: true });

      // 1. Read-only policy() inspection + policy.* tamper guard.
      const pol = await db.policy();
      assert.equal(pol.mergeConflict, false);
      assert.equal(pol.policy.secrets, 'off');
      assert.equal(pol.policy.pii, 'off');
      await assert.rejects(
        () => db.rememberKeyed('policy.privacy', 'tamper'),
        (err) => err instanceof InvalidArgumentError && err.code === 'MNEMO_INVALID_ARGUMENT'
      );

      // 2. commitDeltas dryRun -> live -> replay idempotency -> conflict.
      const batch = {
        eventId: 'evt-node-001',
        commitMessage: 'Atomic node commit',
        facts: [
          {
            key: 'rule.backup-encrypt',
            content: 'Encrypt all backups at rest with AES-256.',
            memoryType: 'procedural',
            refs: ['file:docs/security.md'],
            confirm: true,
            confirmedBy: 'node-test',
            pinned: true,
            pinScope: 'sec',
          },
          {
            key: 'fact.region',
            content: 'Primary deployment runs in us-west-2.',
            memoryType: 'semantic',
            epistemic: 'hypothesis',
            pinned: true,
            pinScope: 'ops',
          },
        ],
        dryRun: true,
      };

      const dry = await db.commitDeltas(batch);
      assert.equal(dry.dryRun, true);
      assert.equal(dry.alreadyApplied, false);
      assert.equal(dry.factsAdded, 2);
      assert.equal(dry.txnId ?? null, null);
      assert.equal((await db.pinned()).items.length, 0);

      const live = await db.commitDeltas({ ...batch, dryRun: false });
      assert.equal(live.dryRun, false);
      assert.equal(live.alreadyApplied, false);
      assert.equal(live.factsAdded, 2);
      assert.equal(live.eventId, 'evt-node-001');
      assert.equal(live.commitMessage, 'Atomic node commit');
      assert.ok(live.txnId !== null && live.txnId !== undefined);
      assert.equal(live.factOutcomes.length, 2);
      assert.equal(live.factOutcomes[0].confirmed, true);

      const replay = await db.commitDeltas({ ...batch, dryRun: false });
      assert.equal(replay.alreadyApplied, true);
      assert.equal(replay.txnId ?? null, null);

      await assert.rejects(
        () =>
          db.commitDeltas({
            eventId: 'evt-node-001',
            facts: [{ key: 'rule.backup-encrypt', content: 'Different content' }],
          }),
        (err) => err instanceof InvalidArgumentError && err.code === 'MNEMO_INVALID_ARGUMENT'
      );

      // 3. pinned() verbatim + overflow InvalidArgumentError + unlimited + visibility.
      await db.rememberKeyed('priv.secret-rule', 'Private pinned note', {
        visibility: 'private',
        pinned: true,
        pinScope: 'sec',
      });
      const allPin = await db.pinned();
      assert.deepEqual(
        allPin.items.map((i) => i.key),
        ['fact.region', 'rule.backup-encrypt']
      );
      const secPin = await db.pinned({ scope: 'sec' });
      assert.deepEqual(
        secPin.items.map((i) => i.key),
        ['rule.backup-encrypt']
      );
      assert.ok(secPin.rendered.includes('Encrypt all backups'));

      await assert.rejects(
        () => db.pinned({ budgetBytes: 10 }),
        (err) =>
          err instanceof InvalidArgumentError &&
          err.code === 'MNEMO_INVALID_ARGUMENT' &&
          /overflow/i.test(err.message)
      );

      const unlim = await db.pinned({ budgetBytes: 10, unlimited: true });
      assert.equal(unlim.items.length, 2);

      // 4. RB-028.4: update() pinned: false / pinScope: null / pinScope: 'rescoped'
      const firstId = allPin.items[0].id;
      await db.update(firstId, { pinned: false });
      assert.equal((await db.pinned()).items.length, 1);
      await db.update(firstId, { pinScope: 'rescoped' });
      assert.equal((await db.pinned({ scope: 'rescoped' })).items.length, 1);
      await db.update(firstId, { pinScope: null });
      assert.equal((await db.pinned({ scope: 'rescoped' })).items.length, 0);
      assert.equal((await db.pinned()).items.length, 2);

      // 5. RB-028.3 & RB-028.4: cross-surface eventDigest invariance (dryRun:true == dryRun:false),
      // YYYY-MM-DD asOf/reviewBy, expires duration, message alias, and SharedMnemo commitDeltas with turns+essence!
      const dateBatch = {
        eventId: 'evt-node-dates-001',
        message: 'Node date & expires batch',
        facts: [
          {
            key: 'fact.dated',
            content: 'Dated fact with expires string',
            asOf: '2026-12-01',
            reviewBy: '2027-01-15',
            expires: '30d',
            pinScope: 'dates',
          },
        ],
        essenceOps: [
          { kind: 'add', project: true, section: 'next', text: 'Verify SharedMnemo essence' },
        ],
        threadId: 'th-shared-1',
        turns: [{ turnId: 'u1', role: 'user', content: 'Hello shared commitDeltas' }],
      };
      const dryDates = await db.commitDeltas({ ...dateBatch, dryRun: true });
      assert.equal(dryDates.dryRun, true);
      assert.equal(dryDates.commitMessage, 'Node date & expires batch');

      await db.flush();
      await db.close();
      db = undefined;

      // Reopen in SharedMnemo mode and run BOTH dryRun:true and live commitDeltas with turns + essence!
      const sh = await Mnemo.openShared(dbPath, 'pw-280');
      try {
        sh.setEmbedder(deterministicEmbed, { name: 'test-det', dimensions: 4, normalize: true });
        const shDry = await sh.commitDeltas({ ...dateBatch, dryRun: true });
        assert.equal(shDry.dryRun, true);
        assert.equal(shDry.eventDigest, dryDates.eventDigest);

        const shLive = await sh.commitDeltas({ ...dateBatch, dryRun: false });
        assert.equal(shLive.dryRun, false);
        assert.equal(shLive.alreadyApplied, false);
        assert.equal(shLive.eventDigest, shDry.eventDigest);
        assert.equal(shLive.factsAdded, 1);
        assert.equal(shLive.essenceOpsApplied, 1);
        assert.equal(shLive.turnsAdded, 1);

        const shReplay = await sh.commitDeltas({ ...dateBatch, dryRun: false });
        assert.equal(shReplay.alreadyApplied, true);
        assert.equal(shReplay.eventDigest, shLive.eventDigest);
      } finally {
        await sh.close();
      }
    } finally {
      if (db) await db.close().catch(() => {});
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it('supports v0.29.0 threadSearch contextTurns with same-thread non-marker isolation', async () => {
    const dir = makeTmpDir();
    const dbPath = path.join(dir, 'v0290.mnemo');
    let db;
    try {
      db = await Mnemo.create(dbPath, 'pw-290', { dimensions: 4, kdf: 'fast' });
      db.setEmbedder(deterministicEmbed, { name: 'test-det', dimensions: 4, normalize: true });

      await db.threadAppend('th-node-1', [
        { turnId: 'n0', role: 'user', content: 'Context setup: zero-downtime migration plan.', timestamp: 1700000000 },
        { turnId: 'n1', role: 'tool', content: '[tool_result ok, 12 bytes]', timestamp: 1700000010 },
        { turnId: 'n2', role: 'assistant', content: 'Verified canary_v0290_node_token switchover.', timestamp: 1700000020 },
      ]);
      await db.threadAppend('th-node-2', [
        { turnId: 'm0', role: 'user', content: 'Isolated thread canary_v0290_node_token at seq 0.', timestamp: 1700000030 },
      ]);

      const hits0 = await db.threadSearch('canary_v0290_node_token', { contextTurns: 0 });
      assert.equal(hits0.length, 2);
      for (const h of hits0) {
        assert.equal(h.precedingContext, undefined);
      }

      const hits2 = await db.threadSearch('canary_v0290_node_token', { contextTurns: 2 });
      assert.equal(hits2.length, 2);
      const h1 = hits2.find((h) => h.threadId === 'th-node-1');
      const h2 = hits2.find((h) => h.threadId === 'th-node-2');
      assert.ok(h1 && h2);
      assert.equal(h2.precedingContext, undefined);
      assert.equal(h1.precedingContext?.length, 1);
      assert.equal(h1.precedingContext[0].seq, 0);
      assert.equal(h1.precedingContext[0].role, 'user');
      assert.ok(h1.precedingContext[0].content.includes('zero-downtime migration'));

      await assert.rejects(
        () => db.threadSearch('canary_v0290_node_token', { contextTurns: 4 }),
        (err) => err instanceof InvalidArgumentError && err.code === 'MNEMO_INVALID_ARGUMENT'
      );
    } finally {
      if (db) await db.close().catch(() => {});
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  test('renderWiki returns all 5 deterministic, timestamp-free Obsidian+GitHub wiki files', async () => {
    const { dir, file } = tmpBrain('render_wiki');
    let db;
    try {
      db = await Mnemo.create(file, PASS, { dimensions: 4, kdf: 'fast' });
      const res = await db.rememberKeyed(
        'decision.storage',
        'Keep all state in one encrypted file.',
        [1, 0, 0, 0],
        { memoryType: 'semantic' }
      );
      await db.confirm(res.id);
      await db.rememberKeyed(
        'dead_end.async-wal',
        'Async WAL caused torn tail frames.',
        [0, 1, 0, 0],
        { memoryType: 'episodic', metadata: { '_mnemo.epistemic': 'hypothesis' } }
      );
      await db.flush();

      const w1 = await db.renderWiki();
      const w2 = await db.renderWiki();
      assert.deepEqual(w1, w2);
      assert.deepEqual(
        Object.keys(w1.files).sort(),
        ['dead-ends.md', 'decisions.md', 'hypotheses.md', 'index.md', 'invariants.md']
      );
      assert.equal(w1.counts.decisions, 1);
      assert.equal(w1.counts.deadEnds, 1);
      assert.equal(w1.counts.hypotheses, 1);
      assert.ok(w1.files['index.md'].includes('[Decisions](./decisions.md)'));
      assert.ok(!w1.files['index.md'].includes('[['));
      assert.ok(w1.files['decisions.md'].includes('decision.storage'));
      assert.ok(w1.files['hypotheses.md'].includes('mnemo confirm dead_end.async-wal'));
    } finally {
      if (db) await db.close().catch(() => {});
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
});
