import {
  Mnemo,
  Database,
  BrainSet,
  buildInfo,
  generateKey,
  builtinEmbedderInfo,
  compactFile,
  MnemoError,
  ReadOnlyError,
  WrongPassphraseError,
  ClosedError,
  type RecallHit,
  type MemoryObject,
  type WhyReport,
  type BriefReport,
  type FederatedRecallResult,
  type BrainSetStatus,
} from '../index.js';
import { mnemoTools, mnemoMiddleware } from '../vercel-ai.js';
import { MnemoStore, type StoreItem, type SearchItem } from '../langgraph.js';
import {
  mnemoToolDefinitions,
  toOpenAIAgentsTools,
  toMastraTools,
} from '../agents.js';
import openClawPlugin, {
  createOpenClawPlugin,
  type OpenClawPluginDescriptor,
} from '../openclaw.js';

// Strict compile-time verification of the public TypeScript surface.
async function typecheckSurface(): Promise<void> {
  const bi = buildInfo();
  const _ver: string = bi.version;
  const _key: Buffer = generateKey();
  const _embInfo = builtinEmbedderInfo();
  void _ver;
  void _embInfo;

  const db: Mnemo = await Mnemo.create('/tmp/example.mnemo', 'pw', {
    dimensions: 4,
    kdf: 'fast',
  });
  const _alias: typeof Mnemo = Database;
  void _alias;

  db.setEmbedder(
    async (texts: string[]) => texts.map(() => new Float32Array([1, 0, 0, 0])),
    { name: 'demo', dimensions: 4, normalize: true }
  );
  await db.useBuiltinEmbedder();

  const id: string = await db.remember('hello', new Float32Array([1, 0, 0, 0]), {
    memoryType: 'semantic',
    importance: 0.8,
    visibility: 'team',
    refs: ['file:src/main.ts'],
    confirm: true,
  });
  const id2: string = await db.remember('hello2', [0, 1, 0, 0]);
  const id3: string = await db.rememberText('hello3', { key: 'k.hello' });
  const keyed = await db.rememberKeyed('k.hello', 'hello4', { confirm: true });
  await db.update(id, { importance: 0.9, metadataSet: { ok: true } });
  const mem: MemoryObject = await db.get(id);
  const _vec: Float32Array = mem.vector;
  void _vec;
  void id2;
  void id3;
  void keyed;

  const hits: RecallHit[] = await db.recall(new Float32Array([1, 0, 0, 0]), {
    topK: 5,
    confirmedOnly: true,
    visibility: ['public', 'team'],
    filter: { sessionId: 's1', metadata: { ok: true, count: { $gte: 1 } } },
  });
  const hitsText: RecallHit[] = await db.recallText('hello', { maxBytes: 2048 });
  const budgeted = await db.recallTextBudgeted('hello', { confirmedOnly: true });
  void hits;
  void hitsText;
  void budgeted;

  const confirmed: MemoryObject = await db.confirm('k.hello', {
    refs: ['pr:1'],
    confirmedBy: 'alice',
  });
  const whyRep: WhyReport = await db.why('file:src/main.ts', { budgetBytes: 4096 });
  const briefRep: BriefReport = await db.brief({ pr: true, since: '2026-01-01' });
  void confirmed;
  void whyRep;
  void briefRep;

  await db.threadAppend('t1', [{ turnId: '1', role: 'user', content: 'hi' }]);
  await db.threadList(5);
  await db.threadSearch('hi', { threadId: 't1' });
  await db.threadRead('t1', { fromSeq: 0, maxBytes: 4096 });

  const eid = await db.essenceAdd({ project: true, section: 'open', text: 'item' });
  await db.essenceUpdate(eid, { text: 'item2' });
  await db.essenceResolve(eid);
  await db.essenceRender({ project: true, withIds: true });

  await db.cachePut('ns', 'k', 'val', { ttlSecs: 60 });
  await db.cacheGet('ns', 'k');
  await db.cachePutSemantic('ns', 'k2', [1, 0, 0, 0], Buffer.from('v'), {
    model: 'demo',
  });
  await db.cacheGetSemantic('ns', new Float32Array([1, 0, 0, 0]), {
    model: 'demo',
    threshold: 0.95,
  });
  await db.cacheStats('ns');

  await db.flush();
  await db.stats();
  await db.about();
  await db.verify();
  await db.compact();
  const snaps = await db.snapshots();
  if (snaps.length > 0) {
    await db.restore(snaps[0].txnId);
  }
  await db.delete(id);
  await db.forget(id);
  await db.history('k.hello');
  await db.close();

  const syncDb = Mnemo.openSync('/tmp/example.mnemo', { key: _key, readOnly: true });
  syncDb.recallSync([1, 0, 0, 0]);
  syncDb.getSync(id);
  syncDb.cacheGetSync('ns', 'k');
  syncDb[Symbol.dispose]();

  await Mnemo.openWithKeychain('/tmp/example.mnemo');
  await Mnemo.openShared('/tmp/example.mnemo', 'pw');
  await compactFile('/tmp/example.mnemo', 'pw');

  const bs = await BrainSet.open('/tmp/example.mnemo', { passphrase: 'pw' });
  const bsStr = await BrainSet.open('/tmp/example.mnemo', 'pw');
  const bsNewStr = new BrainSet('/tmp/example.mnemo', 'pw');
  void bsStr;
  void bsNewStr;
  await bs.attach('team', '/tmp/team.mnemo', { mode: 'ro', passphrase: 'pw' });
  const fed: FederatedRecallResult = await bs.recallText('hello', { topK: 5 });
  const _mode: 'ro' | 'rw' = fed.hits[0].brainMode;
  const _statusMode: 'ro' | 'rw' = fed.brains[0].mode;
  void _mode;
  void _statusMode;
  await bs.rememberText('note', { brain: 'primary', vector: [1, 0, 0, 0], epistemic: 'fact' });
  // @ts-expect-error RB-027.3: 'unconfirmed' is not a valid epistemic input
  await db.remember('bad', [1, 0, 0, 0], { epistemic: 'unconfirmed' });
  // @ts-expect-error RB-027.3: 'unconfirmed' is not a valid BrainSet epistemic input
  await bs.rememberText('bad', { epistemic: 'unconfirmed', vector: [1, 0, 0, 0] });
  const fedWhy: WhyReport = await bs.why('file:src/main.ts');
  const bsStatus: BrainSetStatus = await bs.status();
  void fed;
  void fedWhy;
  void bsStatus;
  await bs[Symbol.asyncDispose]();

  const _bsSync = new BrainSet(null);
  _bsSync[Symbol.dispose]();

  const e1: MnemoError = new ReadOnlyError('ro');
  const e2: MnemoError = new WrongPassphraseError('wp');
  const e3: MnemoError = new ClosedError('closed');
  void e1;
  void e2;
  void e3;

  // Subpath integrations strict typecheck (vercel-ai, langgraph, agents).
  const vaiTools = mnemoTools(db, {
    schemaFactory: (s) => ({ wrapped: s }),
  });
  await vaiTools.recall.execute({ query: 'hello' });
  const mwV2 = mnemoMiddleware(db, { specificationVersion: 'v2' });
  const mwV3 = mnemoMiddleware(db, { specificationVersion: 'v3', cacheTtlSecs: 60 });
  const mwBrainSet = mnemoMiddleware(bs, { specificationVersion: 'v3' });
  void mwV2;
  void mwV3;
  void mwBrainSet;

  const store = new MnemoStore(db);
  await store.put(['user_1', 'prefs'], 'theme', { mode: 'dark' });
  const item: StoreItem | null = await store.get(['user_1', 'prefs'], 'theme');
  const searched: SearchItem[] = await store.search(['user_1'], { query: 'dark', limit: 5 });
  const namespaces: string[][] = await store.listNamespaces({ prefix: ['user_1'], maxDepth: 2 });
  await store.batch([
    { namespace: ['user_1'], key: 'k', value: { ok: true } },
    { namespacePrefix: ['user_1'] },
  ]);
  await store.delete(['user_1', 'prefs'], 'theme');
  void item;
  void searched;
  void namespaces;

  const defs = mnemoToolDefinitions(db, {
    defaultAgentId: 'agent-a',
    requireAgentScope: true,
  });
  const oai = toOpenAIAgentsTools(db, { defaultAgentId: 'agent-a', requireAgentScope: true });
  const mastra = toMastraTools(db, { defaultAgentId: 'agent-a', requireAgentScope: true });
  const mwScoped = mnemoMiddleware(db, {
    specificationVersion: 'v3',
    agentId: 'agent-a',
    requireAgentScope: true,
  });
  const mwScopedAlias = mnemoMiddleware(db, {
    defaultAgentId: 'agent-a',
    requireAgentScope: true,
  });
  void mwScoped;
  void mwScopedAlias;
  await oai[0].invoke({}, '{"query":"hello"}');
  await mastra.recall.execute({ context: { query: 'hello' } });
  const wiki = await db.renderWiki();
  const wikiDecisionsCount: number = wiki.counts.decisions;
  const wikiIndex: string | undefined = wiki.files['index.md'];
  const ocDefault: OpenClawPluginDescriptor = openClawPlugin;
  const ocCustom: OpenClawPluginDescriptor = createOpenClawPlugin({
    db,
    config: { autoRecall: true, autoCapture: true, maxRecallBytes: 4000 },
  });
  void ocDefault;
  void ocCustom;
  void wikiDecisionsCount;
  void wikiIndex;
  void defs;
}

void typecheckSurface;
