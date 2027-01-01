#!/usr/bin/env node
// Apache-2.0 — emnemo PR Decision Brief composite GitHub Action runner.
// Strictly read-only, zero passphrase, SHA256SUMS-verified binary download,
// fork-PR safe (falls back to GITHUB_STEP_SUMMARY on 401/403), sticky comment
// idempotency via `<!-- emnemo-pr-brief -->`.

import crypto from 'node:crypto';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

export const STICKY_MARKER = '<!-- emnemo-pr-brief -->';
const RELEASE_REPO = 'toarchkumar/mnemo';
const VERSION_RE = /^v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;
const SHA256_RE = /^[0-9a-f]{64}$/;

/**
 * Resolve the emnemo GitHub Release target triple and binary extension for the
 * current runner platform/arch.
 */
export function resolveTarget(platform = process.platform, arch = process.arch) {
  if (platform === 'linux' && arch === 'x64') {
    return { target: 'x86_64-unknown-linux-gnu', ext: '' };
  }
  if (platform === 'linux' && arch === 'arm64') {
    return { target: 'aarch64-unknown-linux-gnu', ext: '' };
  }
  if (platform === 'darwin' && arch === 'arm64') {
    return { target: 'aarch64-apple-darwin', ext: '' };
  }
  if (platform === 'darwin' && arch === 'x64') {
    return { target: 'x86_64-apple-darwin', ext: '' };
  }
  if (platform === 'win32' && arch === 'x64') {
    return { target: 'x86_64-pc-windows-msvc', ext: '.exe' };
  }
  throw new Error(`Unsupported runner platform/arch for emnemo binary: ${platform}/${arch}`);
}

/**
 * Parse a `SHA256SUMS` file (`<64-hex>  <filename>`) into a Map<filename, sha256>.
 */
export function parseSha256Sums(text) {
  const map = new Map();
  for (const rawLine of String(text || '').split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith('#')) continue;
    const match = /^([0-9a-fA-F]{64})\s+\*?(.+)$/.exec(line);
    if (!match) continue;
    map.set(match[2].trim(), match[1].toLowerCase());
  }
  return map;
}

/**
 * Verify a buffer's SHA-256 digest against the expected lowercase hex digest
 * using constant-time comparison. Fails closed on missing/invalid digest.
 */
export function verifySha256(bytes, expectedHex, label = 'binary') {
  const normExpected = String(expectedHex || '').trim().toLowerCase();
  if (!SHA256_RE.test(normExpected)) {
    throw new Error(`Invalid or missing SHA-256 checksum for ${label}`);
  }
  const actualHex = crypto.createHash('sha256').update(bytes).digest('hex');
  const a = Buffer.from(actualHex, 'hex');
  const b = Buffer.from(normExpected, 'hex');
  if (a.length !== b.length || !crypto.timingSafeEqual(a, b)) {
    throw new Error(
      `SHA-256 checksum mismatch for ${label}: expected ${normExpected}, got ${actualHex}`
    );
  }
  return actualHex;
}

function assertPathWithinRoot(full, displayLabel, realRoot) {
  let lstat;
  try {
    lstat = fs.lstatSync(full);
  } catch (err) {
    if (err && err.code === 'ENOENT') return false;
    throw err;
  }
  if (lstat.isSymbolicLink()) {
    throw new Error(`Refusing symbolic link source path: ${displayLabel}`);
  }
  const realFull = fs.realpathSync(full);
  if (realFull !== realRoot && !realFull.startsWith(realRoot + path.sep)) {
    throw new Error(
      `Refusing source path outside repository workspace (${displayLabel} resolves outside ${realRoot})`
    );
  }
  if (lstat.isDirectory()) {
    for (const wikiFile of ['decisions.md', 'dead-ends.md', 'hypotheses.md', 'invariants.md']) {
      const child = path.join(full, wikiFile);
      let childLstat;
      try {
        childLstat = fs.lstatSync(child);
      } catch (err) {
        if (err && err.code === 'ENOENT') continue;
        throw err;
      }
      if (childLstat.isSymbolicLink()) {
        throw new Error(`Refusing symbolic link inside wiki source directory: ${displayLabel}/${wikiFile}`);
      }
      const realChild = fs.realpathSync(child);
      if (realChild !== realRoot && !realChild.startsWith(realRoot + path.sep)) {
        throw new Error(
          `Refusing wiki file resolving outside repository workspace: ${displayLabel}/${wikiFile}`
        );
      }
    }
  }
  return true;
}

/**
 * Resolve the export source path: explicit `inputSource`, else auto-detect
 * `docs/brain.md`, else `docs/memory`. Rejects symlinks and any path escaping
 * `cwd` (RB-039.2).
 */
export function resolveSourcePath(inputSource, cwd = process.cwd()) {
  const realRoot = fs.realpathSync(cwd);
  const explicit = String(inputSource || '').trim();
  if (explicit) {
    const full = path.resolve(cwd, explicit);
    if (!assertPathWithinRoot(full, explicit, realRoot)) {
      throw new Error(`Configured source path does not exist: ${explicit}`);
    }
    return { fullPath: full, displayPath: explicit };
  }
  for (const candidate of ['docs/brain.md', 'docs/memory']) {
    const full = path.resolve(cwd, candidate);
    if (assertPathWithinRoot(full, candidate, realRoot)) {
      return { fullPath: full, displayPath: candidate };
    }
  }
  return null;
}

/**
 * Count matched provenance entries in a `BriefReport` JSON payload.
 */
export function countMatchedEntries(report) {
  if (!report || typeof report !== 'object') return 0;
  const buckets = ['facts', 'dead_ends', 'unconfirmed', 'hypotheses', 'superseded_or_stale'];
  let total = 0;
  for (const k of buckets) {
    if (Array.isArray(report[k])) total += report[k].length;
  }
  return total;
}

function neutralizeMentionsInProse(text) {
  return text.replace(
    /(^|[^A-Za-z0-9._%+-])@([A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?(?:\/[A-Za-z0-9._-]+)?)/g,
    '$1@\u200b$2'
  );
}

function neutralizeInlineCodeAware(line) {
  let out = '';
  let i = 0;
  let proseStart = 0;
  while (i < line.length) {
    if (line[i] === '`') {
      let tickLen = 0;
      while (i + tickLen < line.length && line[i + tickLen] === '`') {
        tickLen += 1;
      }
      const delim = '`'.repeat(tickLen);
      const closeIdx = line.indexOf(delim, i + tickLen);
      if (closeIdx !== -1) {
        out += neutralizeMentionsInProse(line.slice(proseStart, i));
        out += line.slice(i, closeIdx + tickLen);
        i = closeIdx + tickLen;
        proseStart = i;
        continue;
      }
      i += tickLen;
      continue;
    }
    i += 1;
  }
  out += neutralizeMentionsInProse(line.slice(proseStart));
  return out;
}

/**
 * Neutralize bare `@username` mentions outside backticks/fences and escape
 * stray HTML comment delimiters (`<!--` / `-->`) so external handles never
 * trigger PR ping-spam and truncated snippets never swallow the comment footer
 * (RB-039.3).
 */
export function sanitizeCommentBody(markdown) {
  const lines = String(markdown || '').split('\n');
  let activeFence = null;
  const processed = lines.map((rawLine) => {
    const line = rawLine.replace(/\r$/, '');
    const leadMatch = /^( {0,3})(`{3,}|~{3,})(.*)$/.exec(line);
    if (!activeFence && leadMatch) {
      const marker = leadMatch[2];
      const info = leadMatch[3];
      if (marker[0] === '~' || !info.includes('`')) {
        activeFence = { ch: marker[0], len: marker.length };
        return line;
      }
    } else if (activeFence) {
      const closeMatch = /^( {0,3})(`{3,}|~{3,})\s*$/.exec(line);
      if (
        closeMatch &&
        closeMatch[2][0] === activeFence.ch &&
        closeMatch[2].length >= activeFence.len
      ) {
        activeFence = null;
      }
      return line;
    }
    return neutralizeInlineCodeAware(line);
  });
  return processed
    .join('\n')
    .replace(/<!--/g, '&lt;!--')
    .replace(/-->/g, '--&gt;');
}

/**
 * Wrap rendered Markdown with the sticky comment marker and concise 1-line footer.
 */
export function formatStickyComment(markdown, sourceDisplay) {
  const body = sanitizeCommentBody(String(markdown || '').trim());
  const safeSource = String(sourceDisplay || 'docs/brain.md').replace(/[`\r\n]/g, '');
  return [
    STICKY_MARKER,
    body,
    '',
    '---',
    `*Decision Brief generated by [emnemo](https://emnemo.com) from \`${safeSource}\` (read-only, zero-passphrase).*`,
  ].join('\n');
}

/**
 * Download and strictly verify the emnemo CLI binary for `version` against
 * the GitHub Release `SHA256SUMS` file.
 */
export async function downloadVerifiedBinary(version, fetchImpl = globalThis.fetch) {
  const tag = String(version || '').trim();
  if (!VERSION_RE.test(tag)) {
    throw new Error(`Invalid emnemo release version '${tag}': expected tag like v0.34.0`);
  }
  const { target, ext } = resolveTarget();
  const assetName = `mnemo-${tag}-${target}${ext}`;
  const baseUrl = `https://github.com/${RELEASE_REPO}/releases/download/${tag}`;

  const sumsRes = await fetchImpl(`${baseUrl}/SHA256SUMS`, {
    headers: { 'User-Agent': 'emnemo-pr-brief-action' },
  });
  if (!sumsRes.ok) {
    throw new Error(`Failed to fetch SHA256SUMS for ${tag}: HTTP ${sumsRes.status}`);
  }
  const sumsMap = parseSha256Sums(await sumsRes.text());
  const expectedSha = sumsMap.get(assetName);
  if (!expectedSha) {
    throw new Error(`SHA256SUMS for ${tag} does not list ${assetName}`);
  }

  const binRes = await fetchImpl(`${baseUrl}/${assetName}`, {
    headers: { 'User-Agent': 'emnemo-pr-brief-action' },
  });
  if (!binRes.ok) {
    throw new Error(`Failed to download ${assetName}: HTTP ${binRes.status}`);
  }
  const bytes = Buffer.from(await binRes.arrayBuffer());
  verifySha256(bytes, expectedSha, assetName);

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'emnemo-pr-brief-'));
  const binPath = path.join(tmpDir, process.platform === 'win32' ? 'mnemo.exe' : 'mnemo');
  fs.writeFileSync(binPath, bytes, { mode: 0o755 });
  if (process.platform !== 'win32') {
    fs.chmodSync(binPath, 0o755);
  }
  return { binPath, tmpDir };
}

async function githubRequest(apiUrl, token, method, endpoint, bodyObj, fetchImpl = globalThis.fetch) {
  const headers = {
    Accept: 'application/vnd.github+json',
    'X-GitHub-Api-Version': '2022-11-28',
    'User-Agent': 'emnemo-pr-brief-action',
  };
  if (token) {
    headers.Authorization = `Bearer ${token}`;
  }
  const init = { method, headers };
  if (bodyObj !== undefined) {
    headers['Content-Type'] = 'application/json';
    init.body = JSON.stringify(bodyObj);
  }
  return fetchImpl(`${apiUrl}${endpoint}`, init);
}

/**
 * Fetch changed file paths for a PR via GitHub REST API (including renamed
 * `previous_filename` entries), falling back to `git diff --name-only --no-renames`
 * ONLY when the API was not available (RB-039.1).
 */
export async function fetchChangedFiles({
  apiUrl,
  repo,
  prNumber,
  token,
  baseSha,
  headSha,
  cwd = process.cwd(),
  fetchImpl = globalThis.fetch,
}) {
  if (repo && prNumber && token) {
    const files = [];
    const seen = new Set();
    let apiSucceeded = false;
    for (let page = 1; page <= 30; page += 1) {
      const res = await githubRequest(
        apiUrl,
        token,
        'GET',
        `/repos/${repo}/pulls/${prNumber}/files?per_page=100&page=${page}`,
        undefined,
        fetchImpl
      );
      if (!res.ok) {
        if (page === 1 && baseSha && headSha) break;
        throw new Error(`Failed to list PR #${prNumber} files: HTTP ${res.status}`);
      }
      apiSucceeded = true;
      const batch = await res.json();
      if (!Array.isArray(batch) || batch.length === 0) break;
      for (const item of batch) {
        if (!item || typeof item !== 'object') continue;
        for (const candidate of [item.filename, item.previous_filename]) {
          if (typeof candidate === 'string') {
            const trimmed = candidate.trim();
            if (trimmed && !seen.has(trimmed)) {
              seen.add(trimmed);
              files.push(trimmed);
            }
          }
        }
      }
      if (batch.length < 100) break;
    }
    if (apiSucceeded) return files;
  }

  if (baseSha && headSha && !baseSha.startsWith('-') && !headSha.startsWith('-')) {
    try {
      const out = execFileSync(
        'git',
        ['diff', '--name-only', '--no-renames', `${baseSha}...${headSha}`, '--'],
        { cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }
      );
      const seen = new Set();
      const files = [];
      for (const raw of out.split(/\r?\n/)) {
        const trimmed = raw.trim();
        if (trimmed && !seen.has(trimmed)) {
          seen.add(trimmed);
          files.push(trimmed);
        }
      }
      return files;
    } catch (err) {
      const stderr = err && err.stderr ? String(err.stderr).trim() : '';
      const msg = err instanceof Error ? err.message : String(err);
      throw new Error(
        `Failed to resolve changed files via git diff ${baseSha}...${headSha}: ${stderr || msg}. ` +
          `Grant 'pull-requests: read' (or 'write') to github-token or checkout with 'fetch-depth: 0'.`
      );
    }
  }
  return [];
}

async function findStickyCommentId({ apiUrl, repo, prNumber, token, fetchImpl }) {
  for (let page = 1; page <= 20; page += 1) {
    const listRes = await githubRequest(
      apiUrl,
      token,
      'GET',
      `/repos/${repo}/issues/${prNumber}/comments?per_page=100&page=${page}`,
      undefined,
      fetchImpl
    );
    if (listRes.status === 401 || listRes.status === 403 || listRes.status === 404) {
      return {
        ok: false,
        fallbackReason: `HTTP ${listRes.status} listing PR comments (likely read-only fork PR token)`,
      };
    }
    if (!listRes.ok) {
      throw new Error(`Failed to list PR #${prNumber} comments: HTTP ${listRes.status}`);
    }
    const comments = await listRes.json();
    if (!Array.isArray(comments) || comments.length === 0) break;
    const found = comments.find(
      (c) => c && typeof c.body === 'string' && c.body.includes(STICKY_MARKER)
    );
    if (found) {
      return { ok: true, existingId: found.id };
    }
    if (comments.length < 100) break;
  }
  return { ok: true, existingId: null };
}

/**
 * Delete an existing sticky PR comment (`<!-- emnemo-pr-brief -->`) when a
 * follow-up push drops matches to 0 (RB-039.1). Fork-PR safe: gracefully
 * ignores 401/403/404 without throwing.
 */
export async function deleteStickyComment({
  apiUrl,
  repo,
  prNumber,
  token,
  fetchImpl = globalThis.fetch,
}) {
  if (!repo || !prNumber || !token) {
    return { deleted: false, fallbackReason: 'missing repository, PR number, or GitHub token' };
  }
  const lookup = await findStickyCommentId({ apiUrl, repo, prNumber, token, fetchImpl });
  if (!lookup.ok) {
    return { deleted: false, fallbackReason: lookup.fallbackReason };
  }
  if (!lookup.existingId) {
    return { deleted: false };
  }
  const delRes = await githubRequest(
    apiUrl,
    token,
    'DELETE',
    `/repos/${repo}/issues/comments/${lookup.existingId}`,
    undefined,
    fetchImpl
  );
  if (delRes.status === 401 || delRes.status === 403 || delRes.status === 404) {
    return {
      deleted: false,
      fallbackReason: `HTTP ${delRes.status} deleting stale PR comment (likely read-only fork PR token)`,
    };
  }
  if (!delRes.ok) {
    throw new Error(`Failed to DELETE PR comment #${lookup.existingId}: HTTP ${delRes.status}`);
  }
  return { deleted: true, commentId: lookup.existingId };
}

/**
 * Create or update the sticky PR comment (`<!-- emnemo-pr-brief -->`).
 * Fork-PR safe: returns `{ posted: false, fallbackReason }` on 401/403/404
 * instead of throwing.
 */
export async function upsertStickyComment({
  apiUrl,
  repo,
  prNumber,
  token,
  body,
  fetchImpl = globalThis.fetch,
}) {
  if (!repo || !prNumber || !token) {
    return { posted: false, fallbackReason: 'missing repository, PR number, or GitHub token' };
  }

  const lookup = await findStickyCommentId({ apiUrl, repo, prNumber, token, fetchImpl });
  if (!lookup.ok) {
    return { posted: false, fallbackReason: lookup.fallbackReason };
  }
  const existingId = lookup.existingId;

  const endpoint = existingId
    ? `/repos/${repo}/issues/comments/${existingId}`
    : `/repos/${repo}/issues/${prNumber}/comments`;
  const method = existingId ? 'PATCH' : 'POST';

  const writeRes = await githubRequest(apiUrl, token, method, endpoint, { body }, fetchImpl);
  if (writeRes.status === 401 || writeRes.status === 403 || writeRes.status === 404) {
    return {
      posted: false,
      fallbackReason: `HTTP ${writeRes.status} writing PR comment (likely read-only fork PR token)`,
    };
  }
  if (!writeRes.ok) {
    throw new Error(`Failed to ${method} PR comment: HTTP ${writeRes.status}`);
  }
  const saved = await writeRes.json();
  return { posted: true, action: existingId ? 'updated' : 'created', commentId: saved.id };
}

function writeOutput(outputsFile, key, value) {
  if (!outputsFile) return;
  const safeVal = String(value ?? '').replace(/[\r\n]/g, ' ');
  fs.appendFileSync(outputsFile, `${key}=${safeVal}\n`, 'utf8');
}

function writeStepSummary(summaryFile, markdown) {
  if (!summaryFile) return;
  fs.appendFileSync(summaryFile, `${markdown}\n`, 'utf8');
}

/**
 * Main composite action entry point (also directly callable from tests).
 */
export async function runAction(env = process.env, fetchImpl = globalThis.fetch, cwd = process.cwd()) {
  const outputsFile = env.GITHUB_OUTPUT || '';
  const summaryFile = env.GITHUB_STEP_SUMMARY || '';
  const apiUrl = (env.GITHUB_API_URL || 'https://api.github.com').replace(/\/+$/, '');
  const repo = env.GITHUB_REPOSITORY || '';
  const token = env.GITHUB_TOKEN || '';
  const postIfEmpty = String(env.INPUT_POST_IF_EMPTY || 'false').trim().toLowerCase() === 'true';
  const parsedBudget = Number.parseInt(String(env.INPUT_BUDGET || '6144'), 10);
  const budget = Number.isFinite(parsedBudget) && parsedBudget >= 256 ? parsedBudget : 6144;

  const source = resolveSourcePath(env.INPUT_SOURCE || '', cwd);
  if (!source) {
    console.log('::notice::No docs/brain.md or docs/memory directory found; skipping emnemo PR Decision Brief.');
    writeOutput(outputsFile, 'comment-posted', 'false');
    writeOutput(outputsFile, 'matched-count', '0');
    writeOutput(outputsFile, 'source-used', '');
    return { commentPosted: false, matchedCount: 0, sourceUsed: '' };
  }
  writeOutput(outputsFile, 'source-used', source.displayPath);

  let event = {};
  if (env.GITHUB_EVENT_PATH && fs.existsSync(env.GITHUB_EVENT_PATH)) {
    event = JSON.parse(fs.readFileSync(env.GITHUB_EVENT_PATH, 'utf8'));
  }
  const pr = event.pull_request || null;
  const prNumber = pr && typeof pr.number === 'number' ? pr.number : null;
  const baseSha = pr && pr.base && typeof pr.base.sha === 'string' ? pr.base.sha : '';
  const headSha = pr && pr.head && typeof pr.head.sha === 'string' ? pr.head.sha : '';

  const changedFiles = await fetchChangedFiles({
    apiUrl,
    repo,
    prNumber,
    token,
    baseSha,
    headSha,
    cwd,
    fetchImpl,
  });

  if (changedFiles.length === 0 && !postIfEmpty) {
    const del = await deleteStickyComment({ apiUrl, repo, prNumber, token, fetchImpl });
    if (del.deleted) {
      console.log(
        `::notice::No changed files detected for PR; removed stale Decision Brief comment #${del.commentId}.`
      );
    } else {
      console.log('::notice::No changed files detected for PR; skipping emnemo PR Decision Brief.');
    }
    writeOutput(outputsFile, 'comment-posted', 'false');
    writeOutput(outputsFile, 'matched-count', '0');
    return {
      commentPosted: false,
      matchedCount: 0,
      sourceUsed: source.displayPath,
      commentDeleted: del.deleted,
      deletedCommentId: del.commentId,
      fallbackReason: del.fallbackReason,
    };
  }

  let mnemoBin = String(env.INPUT_MNEMO_PATH || '').trim();
  let cleanupDir = null;
  if (!mnemoBin) {
    const dl = await downloadVerifiedBinary(env.INPUT_VERSION || 'v0.34.0', fetchImpl);
    mnemoBin = dl.binPath;
    cleanupDir = dl.tmpDir;
  }

  try {
    const fileInput = changedFiles.join('\n');
    const baseArgs = [
      'brief',
      '--from-export',
      source.fullPath,
      '--changed-files',
      '-',
      '--budget',
      String(budget),
    ];

    const jsonRaw = execFileSync(mnemoBin, [...baseArgs, '--format', 'json'], {
      cwd,
      input: fileInput,
      encoding: 'utf8',
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    const report = JSON.parse(jsonRaw);
    const matchedCount = countMatchedEntries(report);
    writeOutput(outputsFile, 'matched-count', String(matchedCount));

    if (matchedCount === 0 && !postIfEmpty) {
      const del = await deleteStickyComment({ apiUrl, repo, prNumber, token, fetchImpl });
      if (del.deleted) {
        console.log(
          `::notice::Zero decisions or dead ends matched this PR; removed stale comment #${del.commentId}.`
        );
      } else {
        console.log('::notice::Zero decisions or dead ends matched this PR; skipping comment.');
      }
      writeOutput(outputsFile, 'comment-posted', 'false');
      return {
        commentPosted: false,
        matchedCount: 0,
        sourceUsed: source.displayPath,
        commentDeleted: del.deleted,
        deletedCommentId: del.commentId,
        fallbackReason: del.fallbackReason,
      };
    }

    const mdRaw = execFileSync(mnemoBin, [...baseArgs, '--format', 'markdown'], {
      cwd,
      input: fileInput,
      encoding: 'utf8',
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    const commentBody = formatStickyComment(mdRaw, source.displayPath);

    const res = await upsertStickyComment({
      apiUrl,
      repo,
      prNumber,
      token,
      body: commentBody,
      fetchImpl,
    });

    if (res.posted) {
      console.log(`emnemo PR Decision Brief ${res.action} comment #${res.commentId} (${matchedCount} matched).`);
      writeOutput(outputsFile, 'comment-posted', 'true');
      return {
        commentPosted: true,
        matchedCount,
        sourceUsed: source.displayPath,
        action: res.action,
        commentId: res.commentId,
      };
    }

    writeStepSummary(summaryFile, commentBody);
    console.log(
      `::notice::Unable to post PR comment (${res.fallbackReason}). Decision Brief written to job summary instead.`
    );
    writeOutput(outputsFile, 'comment-posted', 'false');
    return {
      commentPosted: false,
      matchedCount,
      sourceUsed: source.displayPath,
      fallbackReason: res.fallbackReason,
    };
  } finally {
    if (cleanupDir) {
      fs.rmSync(cleanupDir, { recursive: true, force: true });
    }
  }
}

const isMain =
  process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href;

if (isMain) {
  runAction().catch((err) => {
    console.error(`::error::${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  });
}
