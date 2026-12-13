#!/usr/bin/env node
/**
 * Zero-dependency npm packaging helper for `mnemo-engine` and its 5 scoped
 * native binary packages (`@emnemo/mnemo-engine-<target>`).
 *
 * Subcommands:
 *   node pack-npm.mjs subpackage --target <target> --binary <path> --out-dir <dir>
 *   node pack-npm.mjs root --out-dir <dir>
 */

import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const NODE_DIR = path.resolve(__dirname, '..');
const REPO_ROOT = path.resolve(NODE_DIR, '..', '..', '..');

const MAX_BINARY_BYTES = 30 * 1024 * 1024; // 30 MiB ceiling per platform target

const TARGET_SPECS = {
  'darwin-arm64': {
    os: ['darwin'],
    cpu: ['arm64'],
    description: 'Prebuilt macOS Apple Silicon (arm64) native binary for mnemo-engine',
  },
  'darwin-x64': {
    os: ['darwin'],
    cpu: ['x64'],
    description: 'Prebuilt macOS Intel (x64) native binary for mnemo-engine',
  },
  'linux-x64-gnu': {
    os: ['linux'],
    cpu: ['x64'],
    libc: ['glibc'],
    description: 'Prebuilt Linux x64 (glibc <= 2.35) native binary for mnemo-engine',
  },
  'linux-arm64-gnu': {
    os: ['linux'],
    cpu: ['arm64'],
    libc: ['glibc'],
    description: 'Prebuilt Linux arm64 (glibc <= 2.35) native binary for mnemo-engine',
  },
  'win32-x64-msvc': {
    os: ['win32'],
    cpu: ['x64'],
    description: 'Prebuilt Windows x64 (MSVC) native binary for mnemo-engine',
  },
};

function parseArgs(argv) {
  const cmd = argv[0];
  const flags = {};
  for (let i = 1; i < argv.length; i++) {
    const arg = argv[i];
    if (arg.startsWith('--')) {
      const key = arg.slice(2);
      const val = argv[i + 1];
      if (!val || val.startsWith('--')) {
        throw new Error(`Missing value for --${key}`);
      }
      flags[key] = val;
      i += 1;
    } else {
      throw new Error(`Unexpected positional argument: ${arg}`);
    }
  }
  return { cmd, flags };
}

function runNpmPack(cwd, outDir) {
  const npmBin = process.platform === 'win32' ? 'npm.cmd' : 'npm';
  const out = execFileSync(npmBin, ['pack', '--pack-destination', outDir, '--json'], {
    cwd,
    encoding: 'utf8',
    shell: process.platform === 'win32',
  });
  const parsed = JSON.parse(out);
  const info = Array.isArray(parsed) ? parsed[0] : parsed;
  if (!info || !info.filename) {
    throw new Error(`npm pack returned unexpected output: ${out}`);
  }
  return info;
}

function readRootManifest() {
  const pkgPath = path.join(NODE_DIR, 'package.json');
  const pkg = JSON.parse(fs.readFileSync(pkgPath, 'utf8'));
  if (pkg.dependencies && Object.keys(pkg.dependencies).length > 0) {
    throw new Error(
      `mnemo-engine package.json must have zero runtime dependencies, found: ${Object.keys(pkg.dependencies).join(', ')}`
    );
  }
  return pkg;
}

function copyLicenseIfPresent(destDir) {
  const licensePath = path.join(REPO_ROOT, 'LICENSE');
  if (fs.existsSync(licensePath)) {
    fs.copyFileSync(licensePath, path.join(destDir, 'LICENSE'));
    return true;
  }
  return false;
}

function packSubpackage({ target, binary, 'out-dir': outDir }) {
  if (!target || !TARGET_SPECS[target]) {
    throw new Error(
      `Unsupported --target '${target}'. Expected one of: ${Object.keys(TARGET_SPECS).join(', ')}`
    );
  }
  if (!binary) {
    throw new Error('Missing required --binary <path>');
  }
  if (!outDir) {
    throw new Error('Missing required --out-dir <dir>');
  }

  const absBinary = path.resolve(binary);
  if (!fs.existsSync(absBinary)) {
    throw new Error(`Native binary not found: ${absBinary}`);
  }
  const stat = fs.statSync(absBinary);
  if (stat.size <= 0) {
    throw new Error(`Native binary is empty: ${absBinary}`);
  }
  if (stat.size >= MAX_BINARY_BYTES) {
    throw new Error(
      `Native binary ${absBinary} is ${(stat.size / (1024 * 1024)).toFixed(2)} MiB, exceeding 30 MiB ceiling`
    );
  }

  const rootPkg = readRootManifest();
  const pkgName = `@emnemo/mnemo-engine-${target}`;
  const optVer = rootPkg.optionalDependencies && rootPkg.optionalDependencies[pkgName];
  if (optVer !== rootPkg.version) {
    throw new Error(
      `optionalDependencies["${pkgName}"] (${optVer}) does not match root package.json version (${rootPkg.version})`
    );
  }

  const absOutDir = path.resolve(outDir);
  fs.mkdirSync(absOutDir, { recursive: true });

  const spec = TARGET_SPECS[target];
  const binaryName = `mnemo-engine.${target}.node`;
  const stageDir = fs.mkdtempSync(path.join(os.tmpdir(), `mnemo-npm-${target}-`));
  try {
    fs.copyFileSync(absBinary, path.join(stageDir, binaryName));
    const hasLicense = copyLicenseIfPresent(stageDir);

    const files = [binaryName, 'README.md'];
    if (hasLicense) files.push('LICENSE');

    const subManifest = {
      name: pkgName,
      version: rootPkg.version,
      description: spec.description,
      license: rootPkg.license,
      homepage: rootPkg.homepage,
      repository: rootPkg.repository,
      bugs: rootPkg.bugs,
      engines: rootPkg.engines,
      os: spec.os,
      cpu: spec.cpu,
      ...(spec.libc ? { libc: spec.libc } : {}),
      main: binaryName,
      files,
      publishConfig: {
        access: 'public',
      },
    };

    fs.writeFileSync(
      path.join(stageDir, 'package.json'),
      `${JSON.stringify(subManifest, null, 2)}\n`,
      'utf8'
    );
    fs.writeFileSync(
      path.join(stageDir, 'README.md'),
      `# \`${pkgName}\`\n\n` +
        `Prebuilt native NAPI-RS v3 binary for [\`mnemo-engine\`](https://www.npmjs.com/package/mnemo-engine) on \`${target}\`.\n\n` +
        `Install \`mnemo-engine\` instead of installing this package directly:\n\n` +
        '```sh\nnpm install mnemo-engine\n```\n',
      'utf8'
    );

    const info = runNpmPack(stageDir, absOutDir);
    const hasBinary = (info.files || []).some((f) => f.path === binaryName);
    if (!hasBinary) {
      throw new Error(`Packed subpackage ${info.filename} is missing ${binaryName}`);
    }
    console.log(
      `Packed ${pkgName}@${rootPkg.version} -> ${info.filename} (binary ${(stat.size / (1024 * 1024)).toFixed(2)} MiB, tarball ${(info.size / (1024 * 1024)).toFixed(2)} MiB)`
    );
  } finally {
    fs.rmSync(stageDir, { recursive: true, force: true });
  }
}

function packRoot({ 'out-dir': outDir }) {
  if (!outDir) {
    throw new Error('Missing required --out-dir <dir>');
  }
  const rootPkg = readRootManifest();
  const absOutDir = path.resolve(outDir);
  fs.mkdirSync(absOutDir, { recursive: true });

  const stageDir = fs.mkdtempSync(path.join(os.tmpdir(), 'mnemo-npm-root-'));
  try {
    fs.copyFileSync(path.join(NODE_DIR, 'package.json'), path.join(stageDir, 'package.json'));
    for (const rel of rootPkg.files || []) {
      const src = path.join(NODE_DIR, rel);
      if (!fs.existsSync(src)) {
        throw new Error(`Missing declared package file: ${rel}`);
      }
      const dst = path.join(stageDir, rel);
      fs.mkdirSync(path.dirname(dst), { recursive: true });
      fs.copyFileSync(src, dst);
    }
    copyLicenseIfPresent(stageDir);

    const info = runNpmPack(stageDir, absOutDir);
    const packedFiles = (info.files || []).map((f) => f.path);
    const strayNode = packedFiles.filter((p) => p.endsWith('.node'));
    if (strayNode.length > 0) {
      throw new Error(`Root tarball must NOT bundle .node binaries, found: ${strayNode.join(', ')}`);
    }
    for (const required of [
      'index.js',
      'index.mjs',
      'index.d.ts',
      'index.d.mts',
      'vercel-ai.js',
      'vercel-ai.mjs',
      'langgraph.js',
      'langgraph.mjs',
      'agents.js',
      'agents.mjs',
      'README.md',
    ]) {
      if (!packedFiles.includes(required)) {
        throw new Error(`Root tarball ${info.filename} is missing required file: ${required}`);
      }
    }
    console.log(
      `Packed ${rootPkg.name}@${rootPkg.version} -> ${info.filename} (${packedFiles.length} files, ${info.size} bytes)`
    );
  } finally {
    fs.rmSync(stageDir, { recursive: true, force: true });
  }
}

const { cmd, flags } = parseArgs(process.argv.slice(2));
if (cmd === 'subpackage') {
  packSubpackage(flags);
} else if (cmd === 'root') {
  packRoot(flags);
} else {
  console.error('Usage: node pack-npm.mjs <subpackage|root> [options]');
  process.exit(1);
}
