import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  STICKY_MARKER,
  countMatchedEntries,
  deleteStickyComment,
  downloadVerifiedBinary,
  fetchChangedFiles,
  formatStickyComment,
  parseSha256Sums,
  resolveSourcePath,
  resolveTarget,
  runAction,
  sanitizeCommentBody,
  upsertStickyComment,
  verifySha256,
} from './pr-brief.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '../..');

function makeJsonResponse(status, obj) {
  return {
    ok: status >= 200 && status < 300,
    status,
    async json() {
      return obj;
    },
    async text() {
      return JSON.stringify(obj);
    },
  };
}

test('parseSha256Sums and verifySha256 pass on valid digest and fail closed on mismatch', () => {
  const payload = Buffer.from('fake-mnemo-binary-bytes');
  const sha = crypto.createHash('sha256').update(payload).digest('hex');
  const sums = parseSha256Sums(
    `${sha}  mnemo-v0.34.0-x86_64-unknown-linux-gnu\n# comment\n`
  );
  assert.equal(sums.get('mnemo-v0.34.0-x86_64-unknown-linux-gnu'), sha);
  assert.equal(verifySha256(payload, sha, 'test-bin'), sha);

  assert.throws(
    () => verifySha256(Buffer.from('tampered'), sha, 'test-bin'),
    /checksum mismatch/
  );
  assert.throws(() => verifySha256(payload, 'not-a-sha', 'test-bin'), /Invalid or missing/);
});

test('resolveTarget maps all 5 release targets and rejects unsupported platforms', () => {
  assert.deepEqual(resolveTarget('linux', 'x64'), {
    target: 'x86_64-unknown-linux-gnu',
    ext: '',
  });
  assert.deepEqual(resolveTarget('linux', 'arm64'), {
    target: 'aarch64-unknown-linux-gnu',
    ext: '',
  });
  assert.deepEqual(resolveTarget('darwin', 'arm64'), {
    target: 'aarch64-apple-darwin',
    ext: '',
  });
  assert.deepEqual(resolveTarget('darwin', 'x64'), {
    target: 'x86_64-apple-darwin',
    ext: '',
  });
  assert.deepEqual(resolveTarget('win32', 'x64'), {
    target: 'x86_64-pc-windows-msvc',
    ext: '.exe',
  });
  assert.throws(() => resolveTarget('freebsd', 'x64'), /Unsupported runner/);
});

test('downloadVerifiedBinary verifies SHA256SUMS and fails closed on tampering', async () => {
  const { target, ext } = resolveTarget();
  const asset = `mnemo-v0.34.0-${target}${ext}`;
  const goodBytes = Buffer.from('#!/bin/sh\necho ok\n');
  const goodSha = crypto.createHash('sha256').update(goodBytes).digest('hex');

  const okFetch = async (url) => {
    if (url.endsWith('/SHA256SUMS')) {
      return { ok: true, status: 200, async text() { return `${goodSha}  ${asset}\n`; } };
    }
    if (url.endsWith(`/${asset}`)) {
      return { ok: true, status: 200, async arrayBuffer() { return goodBytes; } };
    }
    return { ok: false, status: 404 };
  };

  const dl = await downloadVerifiedBinary('v0.34.0', okFetch);
  try {
    assert.ok(fs.existsSync(dl.binPath));
    assert.deepEqual(fs.readFileSync(dl.binPath), goodBytes);
  } finally {
    fs.rmSync(dl.tmpDir, { recursive: true, force: true });
  }

  const badFetch = async (url) => {
    if (url.endsWith('/SHA256SUMS')) {
      return { ok: true, status: 200, async text() { return `${goodSha}  ${asset}\n`; } };
    }
    return { ok: true, status: 200, async arrayBuffer() { return Buffer.from('corrupted'); } };
  };
  await assert.rejects(() => downloadVerifiedBinary('v0.34.0', badFetch), /checksum mismatch/);
  await assert.rejects(() => downloadVerifiedBinary('not-a-tag', okFetch), /Invalid emnemo release/);
});

test('upsertStickyComment creates once, updates idempotently, and handles fork-PR 403 gracefully', async () => {
  const comments = [];
  let nextId = 100;
  const mockFetch = async (url, init) => {
    if (init.method === 'GET' && url.includes('/issues/7/comments')) {
      return makeJsonResponse(200, comments);
    }
    if (init.method === 'POST' && url.includes('/issues/7/comments')) {
      const parsed = JSON.parse(init.body);
      const created = { id: nextId++, body: parsed.body };
      comments.push(created);
      return makeJsonResponse(201, created);
    }
    if (init.method === 'PATCH' && url.includes('/issues/comments/100')) {
      const parsed = JSON.parse(init.body);
      comments[0].body = parsed.body;
      return makeJsonResponse(200, comments[0]);
    }
    throw new Error(`Unexpected request: ${init.method} ${url}`);
  };

  const body1 = formatStickyComment('# Decision Brief\n- first', 'docs/brain.md');
  assert.ok(body1.startsWith(STICKY_MARKER));
  assert.ok(body1.includes('https://emnemo.com'));

  const r1 = await upsertStickyComment({
    apiUrl: 'https://api.github.com',
    repo: 'acme/app',
    prNumber: 7,
    token: 'tok',
    body: body1,
    fetchImpl: mockFetch,
  });
  assert.equal(r1.posted, true);
  assert.equal(r1.action, 'created');
  assert.equal(comments.length, 1);

  const body2 = formatStickyComment('# Decision Brief\n- second', 'docs/brain.md');
  const r2 = await upsertStickyComment({
    apiUrl: 'https://api.github.com',
    repo: 'acme/app',
    prNumber: 7,
    token: 'tok',
    body: body2,
    fetchImpl: mockFetch,
  });
  assert.equal(r2.posted, true);
  assert.equal(r2.action, 'updated');
  assert.equal(comments.length, 1);
  assert.ok(comments[0].body.includes('- second'));

  // Fork-PR 403 must NOT throw.
  const forkFetch = async (url, init) => {
    if (init.method === 'GET') return makeJsonResponse(200, []);
    return makeJsonResponse(403, { message: 'Resource not accessible by integration' });
  };
  const rFork = await upsertStickyComment({
    apiUrl: 'https://api.github.com',
    repo: 'acme/app',
    prNumber: 7,
    token: 'fork-tok',
    body: body2,
    fetchImpl: forkFetch,
  });
  assert.equal(rFork.posted, false);
  assert.match(rFork.fallbackReason, /HTTP 403/);
});

test('runAction end-to-end with real mnemo binary posts sticky comment, skips empty, and falls back on fork 403', async (t) => {
  const mnemoBin = path.join(
    REPO_ROOT,
    'mnemo/target/debug',
    process.platform === 'win32' ? 'mnemo.exe' : 'mnemo'
  );
  if (!fs.existsSync(mnemoBin)) {
    t.skip(`debug mnemo binary not built at ${mnemoBin}`);
    return;
  }

  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'pr-brief-e2e-'));
  try {
    fs.mkdirSync(path.join(tmp, 'docs'), { recursive: true });
    fs.writeFileSync(
      path.join(tmp, 'docs/brain.md'),
      `# mnemo export\n\n\
## 01MA0000000000000000000101\n\n\
- type: semantic\n\
- agent: \`default\`\n\
- key: \`decision.auth\`\n\
- scope: shared\n\
- created: 2026-12-30T00:00:00Z\n\
- importance: 0.9\n\
- metadata: \`{"_mnemo.confirmed_at":1798588800,"_mnemo.epistemic":"fact","_mnemo.key":"decision.auth","_mnemo.refs":["file:src/auth.rs"]}\`\n\n\
\`\`\`text\nUse Ed25519 signatures for session tokens.\n\`\`\`\n\n\
## 01MA0000000000000000000102\n\n\
- type: semantic\n\
- agent: \`default\`\n\
- key: \`dead_end.hs256\`\n\
- scope: shared\n\
- created: 2026-12-30T00:00:00Z\n\
- importance: 0.8\n\
- metadata: \`{"_mnemo.confirmed_at":1798588800,"_mnemo.epistemic":"fact","_mnemo.key":"dead_end.hs256","_mnemo.refs":["file:src"]}\`\n\n\
\`\`\`text\nRejected HS256 shared secrets due to key distribution risk.\n\`\`\`\n`
    );

    const eventPath = path.join(tmp, 'event.json');
    fs.writeFileSync(
      eventPath,
      JSON.stringify({ pull_request: { number: 42, base: { sha: 'aaa' }, head: { sha: 'bbb' } } })
    );
    const outPath = path.join(tmp, 'outputs.txt');
    const summaryPath = path.join(tmp, 'summary.md');

    assert.equal(resolveSourcePath('', tmp).displayPath, 'docs/brain.md');
    assert.equal(countMatchedEntries({ facts: [1], dead_ends: [1] }), 2);

    // 1. Matching PR posts sticky comment with Confirmed Decisions + Dead Ends Avoided.
    const comments = [];
    let prFiles = [{ filename: 'src/auth.rs' }];
    let forbidWrite = false;
    const mockFetch = async (url, init) => {
      if (url.includes('/pulls/42/files')) return makeJsonResponse(200, prFiles);
      if (init.method === 'GET' && url.includes('/issues/42/comments')) {
        return makeJsonResponse(200, comments);
      }
      if (forbidWrite) return makeJsonResponse(403, { message: 'fork read-only' });
      if (init.method === 'POST') {
        const c = { id: 501, body: JSON.parse(init.body).body };
        comments.push(c);
        return makeJsonResponse(201, c);
      }
      if (init.method === 'PATCH') {
        comments[0].body = JSON.parse(init.body).body;
        return makeJsonResponse(200, comments[0]);
      }
      if (init.method === 'DELETE' && url.includes('/issues/comments/501')) {
        comments.length = 0;
        return { ok: true, status: 204, async text() { return ''; }, async json() { return {}; } };
      }
      throw new Error(`Unexpected ${init.method} ${url}`);
    };

    const baseEnv = {
      GITHUB_EVENT_PATH: eventPath,
      GITHUB_REPOSITORY: 'acme/repo',
      GITHUB_TOKEN: 'test-token',
      GITHUB_OUTPUT: outPath,
      GITHUB_STEP_SUMMARY: summaryPath,
      INPUT_MNEMO_PATH: mnemoBin,
      INPUT_BUDGET: '6144',
      INPUT_POST_IF_EMPTY: 'false',
    };

    const r1 = await runAction(baseEnv, mockFetch, tmp);
    assert.equal(r1.commentPosted, true);
    assert.equal(r1.matchedCount, 2);
    assert.equal(r1.action, 'created');
    assert.equal(comments.length, 1);
    assert.ok(comments[0].body.includes(STICKY_MARKER));
    assert.ok(comments[0].body.includes('## Confirmed Decisions'));
    assert.ok(comments[0].body.includes('## Dead Ends Avoided'));
    assert.ok(comments[0].body.includes('https://emnemo.com'));

    // 2. Second run updates the SAME sticky comment (idempotent).
    const r2 = await runAction(baseEnv, mockFetch, tmp);
    assert.equal(r2.action, 'updated');
    assert.equal(comments.length, 1);

    // 3. Unrelated file with post-if-empty=false removes stale sticky comment (RB-039.1).
    prFiles = [{ filename: 'docs/unrelated.md' }];
    const r3 = await runAction(baseEnv, mockFetch, tmp);
    assert.equal(r3.commentPosted, false);
    assert.equal(r3.matchedCount, 0);
    assert.equal(r3.commentDeleted, true);
    assert.equal(r3.deletedCommentId, 501);
    assert.equal(comments.length, 0);

    // 4. Renamed PR file (`previous_filename`) still matches decisions anchored to old path (RB-039.1).
    prFiles = [{ filename: 'src/auth_v2.rs', previous_filename: 'src/auth.rs' }];
    const rRename = await runAction(baseEnv, mockFetch, tmp);
    assert.equal(rRename.commentPosted, true);
    assert.equal(rRename.matchedCount, 2);
    assert.equal(comments.length, 1);

    // 5. Empty-diff PR (API 200 []) removes stale sticky comment without invoking git diff (RB-039.1).
    prFiles = [];
    const rEmpty = await runAction(baseEnv, mockFetch, tmp);
    assert.equal(rEmpty.commentPosted, false);
    assert.equal(rEmpty.matchedCount, 0);
    assert.equal(rEmpty.commentDeleted, true);
    assert.equal(comments.length, 0);

    // 6. Fork-PR 403 writes brief to GITHUB_STEP_SUMMARY and succeeds cleanly.
    prFiles = [{ filename: 'src/auth.rs' }];
    forbidWrite = true;
    const r4 = await runAction(baseEnv, mockFetch, tmp);
    assert.equal(r4.commentPosted, false);
    assert.equal(r4.matchedCount, 2);
    assert.match(r4.fallbackReason, /HTTP 403/);
    const summaryText = fs.readFileSync(summaryPath, 'utf8');
    assert.ok(summaryText.includes('## Confirmed Decisions'));
    assert.ok(summaryText.includes('## Dead Ends Avoided'));
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('fetchChangedFiles trusts empty API 200 [] without git fallback, includes previous_filename, and gives actionable shallow-checkout error (RB-039.1)', async () => {
  // Non-git tmpdir + bogus SHAs: if git diff were called, it would throw!
  const nonGitDir = fs.mkdtempSync(path.join(os.tmpdir(), 'pr-brief-nogit-'));
  try {
    const emptyApiFetch = async () => makeJsonResponse(200, []);
    const emptyFiles = await fetchChangedFiles({
      apiUrl: 'https://api.github.com',
      repo: 'acme/app',
      prNumber: 9,
      token: 'tok',
      baseSha: 'deadbeef0000',
      headSha: 'cafebabe0000',
      cwd: nonGitDir,
      fetchImpl: emptyApiFetch,
    });
    assert.deepEqual(emptyFiles, []);

    // Renamed files include both `filename` and `previous_filename` (deduplicated).
    const renamedApiFetch = async () =>
      makeJsonResponse(200, [
        { filename: 'src/new_auth.rs', previous_filename: 'src/old_auth.rs' },
        { filename: 'src/old_auth.rs' },
      ]);
    const renamedFiles = await fetchChangedFiles({
      apiUrl: 'https://api.github.com',
      repo: 'acme/app',
      prNumber: 9,
      token: 'tok',
      baseSha: 'deadbeef0000',
      headSha: 'cafebabe0000',
      cwd: nonGitDir,
      fetchImpl: renamedApiFetch,
    });
    assert.deepEqual(renamedFiles, ['src/new_auth.rs', 'src/old_auth.rs']);

    // When API fails (403) and shallow/non-git fallback fails, error mentions both remedies.
    const api403Fetch = async () => makeJsonResponse(403, { message: 'forbidden' });
    await assert.rejects(
      () =>
        fetchChangedFiles({
          apiUrl: 'https://api.github.com',
          repo: 'acme/app',
          prNumber: 9,
          token: 'tok',
          baseSha: 'deadbeef0000',
          headSha: 'cafebabe0000',
          cwd: nonGitDir,
          fetchImpl: api403Fetch,
        }),
      /pull-requests: read.*fetch-depth: 0/
    );
  } finally {
    fs.rmSync(nonGitDir, { recursive: true, force: true });
  }
});

test('deleteStickyComment deletes existing sticky comment and ignores fork-PR 403 gracefully (RB-039.1)', async () => {
  const deletedUrls = [];
  const okFetch = async (url, init) => {
    if (init.method === 'GET') {
      return makeJsonResponse(200, [{ id: 888, body: `${STICKY_MARKER}\nold brief` }]);
    }
    if (init.method === 'DELETE') {
      deletedUrls.push(url);
      return { ok: true, status: 204, async text() { return ''; }, async json() { return {}; } };
    }
    throw new Error(`Unexpected ${init.method} ${url}`);
  };
  const delOk = await deleteStickyComment({
    apiUrl: 'https://api.github.com',
    repo: 'acme/app',
    prNumber: 7,
    token: 'tok',
    fetchImpl: okFetch,
  });
  assert.equal(delOk.deleted, true);
  assert.equal(delOk.commentId, 888);
  assert.equal(deletedUrls.length, 1);
  assert.ok(deletedUrls[0].endsWith('/repos/acme/app/issues/comments/888'));

  // Fork-PR 403 on DELETE must NOT throw.
  const fork403Fetch = async (url, init) => {
    if (init.method === 'GET') {
      return makeJsonResponse(200, [{ id: 888, body: `${STICKY_MARKER}\nold brief` }]);
    }
    return makeJsonResponse(403, { message: 'Resource not accessible by integration' });
  };
  const delFork = await deleteStickyComment({
    apiUrl: 'https://api.github.com',
    repo: 'acme/app',
    prNumber: 7,
    token: 'fork-tok',
    fetchImpl: fork403Fetch,
  });
  assert.equal(delFork.deleted, false);
  assert.match(delFork.fallbackReason, /HTTP 403/);
});

test('resolveSourcePath rejects workspace escape (../../) and symlinks (RB-039.2)', () => {
  const parent = fs.mkdtempSync(path.join(os.tmpdir(), 'pr-brief-jail-'));
  const repoDir = path.join(parent, 'repo');
  const outsideFile = path.join(parent, 'secret.md');
  try {
    fs.mkdirSync(path.join(repoDir, 'docs/memory'), { recursive: true });
    fs.writeFileSync(outsideFile, '# secret outside workspace\n');

    // Relative path traversal outside workspace is refused.
    assert.throws(
      () => resolveSourcePath('../secret.md', repoDir),
      /outside repository workspace/
    );

    // Direct symlink at `docs/brain.md` is refused (explicit & auto-detect).
    if (process.platform !== 'win32') {
      const symBrain = path.join(repoDir, 'docs/brain.md');
      fs.symlinkSync(outsideFile, symBrain);
      assert.throws(() => resolveSourcePath('docs/brain.md', repoDir), /symbolic link/);
      assert.throws(() => resolveSourcePath('', repoDir), /symbolic link/);
      fs.unlinkSync(symBrain);

      // Symlink inside `docs/memory/decisions.md` is refused too.
      const symWiki = path.join(repoDir, 'docs/memory/decisions.md');
      fs.symlinkSync(outsideFile, symWiki);
      assert.throws(() => resolveSourcePath('docs/memory', repoDir), /symbolic link/);
      assert.throws(() => resolveSourcePath('', repoDir), /symbolic link/);
    }
  } finally {
    fs.rmSync(parent, { recursive: true, force: true });
  }
});

test('formatStickyComment neutralizes bare @mentions outside code and escapes stray HTML comments (RB-039.3)', () => {
  const raw = [
    '# Decision Brief',
    'Reviewed by @alice and @acme/security-team; contact bob@example.com.',
    'Keep `@emnemo/mnemo-engine` and `@charlie` untouched in inline code.',
    '```js',
    '// @dave inside fenced block stays intact',
    '```',
    'Truncated snippet <!-- unclosed html comment and stray --> marker.',
  ].join('\n');

  const sanitized = sanitizeCommentBody(raw);
  assert.ok(sanitized.includes('@\u200balice'), sanitized);
  assert.ok(sanitized.includes('@\u200bacme/security-team'), sanitized);
  assert.ok(sanitized.includes('bob@example.com'), sanitized);
  assert.ok(sanitized.includes('`@emnemo/mnemo-engine`'), sanitized);
  assert.ok(sanitized.includes('`@charlie`'), sanitized);
  assert.ok(sanitized.includes('// @dave inside fenced block stays intact'), sanitized);
  assert.ok(!sanitized.includes('<!--'), sanitized);
  assert.ok(!sanitized.includes('-->'), sanitized);
  assert.ok(sanitized.includes('&lt;!--'), sanitized);
  assert.ok(sanitized.includes('--&gt;'), sanitized);

  // Sticky marker on line 1 remains intact while body HTML comments stay escaped.
  const comment = formatStickyComment(raw, 'docs/brain.md');
  assert.ok(comment.startsWith(`${STICKY_MARKER}\n`));
  const afterMarker = comment.slice(STICKY_MARKER.length);
  assert.ok(!afterMarker.includes('<!--'));
  assert.ok(comment.includes('https://emnemo.com'));
});
