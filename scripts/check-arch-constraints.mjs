#!/usr/bin/env node
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { checkCssHygiene } from './lib/css-hygiene.mjs';

const EXCLUDED_DIRS = new Set([
  'node_modules',
  'target',
  'dist',
  '.git',
  'generated',
  'vendor',
  '.agents',
]);

function parseArgs(argv) {
  const defaultRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
  let repoRoot = defaultRoot;
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === '--root' && argv[i + 1]) {
      repoRoot = path.resolve(argv[i + 1]);
      i += 1;
    } else if (argv[i].startsWith('--root=')) {
      repoRoot = path.resolve(argv[i].slice('--root='.length));
    }
  }
  return { repoRoot };
}

function walkFiles(dir, predicate, out = []) {
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.isDirectory()) {
      if (EXCLUDED_DIRS.has(entry.name)) continue;
      walkFiles(path.join(dir, entry.name), predicate, out);
    } else {
      const full = path.join(dir, entry.name);
      if (!predicate || predicate(full)) out.push(full);
    }
  }
  return out;
}

function relPath(repoRoot, filePath) {
  return path.relative(repoRoot, filePath).split(path.sep).join('/');
}

function lineNumberAt(text, index) {
  let line = 1;
  for (let i = 0; i < index && i < text.length; i += 1) {
    if (text.charCodeAt(i) === 10) line += 1;
  }
  return line;
}

function wcLineCount(text) {
  if (text.length === 0) return 0;
  let count = 0;
  for (let i = 0; i < text.length; i += 1) {
    if (text.charCodeAt(i) === 10) count += 1;
  }
  return count;
}

function stripSlashComments(src) {
  const out = [];
  let i = 0;
  let quote = null;
  while (i < src.length) {
    const ch = src[i];
    const next = src[i + 1] || '';
    if (quote) {
      out.push(ch);
      if (ch === '\\' && i + 1 < src.length) {
        out.push(src[i + 1]);
        i += 2;
        continue;
      }
      if (ch === quote) quote = null;
      i += 1;
      continue;
    }
    if (ch === '/' && next === '/') {
      out.push(' ', ' ');
      i += 2;
      while (i < src.length && src[i] !== '\n') {
        out.push(' ');
        i += 1;
      }
      continue;
    }
    if (ch === '/' && next === '*') {
      out.push(' ', ' ');
      i += 2;
      while (i < src.length) {
        if (src[i] === '*' && src[i + 1] === '/') {
          out.push(' ', ' ');
          i += 2;
          break;
        }
        out.push(src[i] === '\n' ? '\n' : ' ');
        i += 1;
      }
      continue;
    }
    if (ch === '"' || ch === "'" || ch === '`') {
      quote = ch;
    }
    out.push(ch);
    i += 1;
  }
  return out.join('');
}

function skipRustStringOrComment(src, i) {
  const len = src.length;
  if (src[i] === '/' && src[i + 1] === '/') {
    let j = i + 2;
    while (j < len && src[j] !== '\n') j += 1;
    return j;
  }
  if (src[i] === '/' && src[i + 1] === '*') {
    let depth = 1;
    let j = i + 2;
    while (j < len && depth > 0) {
      if (src[j] === '/' && src[j + 1] === '*') {
        depth += 1;
        j += 2;
      } else if (src[j] === '*' && src[j + 1] === '/') {
        depth -= 1;
        j += 2;
      } else {
        j += 1;
      }
    }
    return j;
  }
  if (src[i] === '"') {
    let j = i + 1;
    while (j < len) {
      if (src[j] === '\\') {
        j += 2;
        continue;
      }
      if (src[j] === '"') return j + 1;
      j += 1;
    }
    return len;
  }
  if (src[i] === 'r' && (src[i + 1] === '"' || src[i + 1] === '#')) {
    let hashes = 0;
    let j = i + 1;
    while (j < len && src[j] === '#') {
      hashes += 1;
      j += 1;
    }
    if (src[j] === '"') {
      j += 1;
      const closer = `"${'#'.repeat(hashes)}`;
      const idx = src.indexOf(closer, j);
      return idx >= 0 ? idx + closer.length : len;
    }
  }
  return i;
}

function readBalancedRustGroup(src, openIdx, openCh, closeCh) {
  let depth = 0;
  let i = openIdx;
  while (i < src.length) {
    const skipped = skipRustStringOrComment(src, i);
    if (skipped > i) {
      i = skipped;
      continue;
    }
    if (src[i] === openCh) depth += 1;
    else if (src[i] === closeCh) {
      depth -= 1;
      if (depth === 0) return i;
    }
    i += 1;
  }
  return -1;
}

function stripRustCfgTestItems(src) {
  const out = [];
  const len = src.length;
  let i = 0;
  while (i < len) {
    const skipped = skipRustStringOrComment(src, i);
    if (skipped > i) {
      out.push(src.slice(i, skipped));
      i = skipped;
      continue;
    }
    if (src[i] === '#' && src[i + 1] === '[') {
      const endBracket = readBalancedRustGroup(src, i + 1, '[', ']');
      if (endBracket > i) {
        const inner = src.slice(i + 2, endBracket).trim();
        if (/^cfg\s*\(\s*test\s*\)$/.test(inner)) {
          let j = endBracket + 1;
          while (j < len) {
            if (/\s/.test(src[j])) {
              j += 1;
              continue;
            }
            const nextSkip = skipRustStringOrComment(src, j);
            if (nextSkip > j) {
              j = nextSkip;
              continue;
            }
            if (src[j] === '#' && src[j + 1] === '[') {
              const nextEnd = readBalancedRustGroup(src, j + 1, '[', ']');
              j = nextEnd > j ? nextEnd + 1 : len;
              continue;
            }
            break;
          }
          while (j < len) {
            const nextSkip = skipRustStringOrComment(src, j);
            if (nextSkip > j) {
              j = nextSkip;
              continue;
            }
            if (src[j] === '(' || src[j] === '[') {
              const closeGroup = readBalancedRustGroup(src, j, src[j], src[j] === '(' ? ')' : ']');
              j = closeGroup >= 0 ? closeGroup + 1 : len;
              continue;
            }
            if (src[j] === '{') {
              const closeBrace = readBalancedRustGroup(src, j, '{', '}');
              j = closeBrace >= 0 ? closeBrace + 1 : len;
              break;
            }
            if (src[j] === ';') {
              j += 1;
              break;
            }
            j += 1;
          }
          for (let k = i; k < j; k += 1) out.push(src[k] === '\n' ? '\n' : ' ');
          i = j;
          continue;
        }
      }
    }
    out.push(src[i]);
    i += 1;
  }
  return out.join('');
}

function extractRustTsExports(content) {
  const prod = stripRustCfgTestItems(content);
  const exported = new Set();
  const len = prod.length;
  let i = 0;
  let pendingTs = [];

  const skipWsComments = (pos) => {
    let p = pos;
    while (p < len) {
      if (/\s/.test(prod[p])) {
        p += 1;
        continue;
      }
      if (prod[p] === '/' && (prod[p + 1] === '/' || prod[p + 1] === '*')) {
        p = skipRustStringOrComment(prod, p);
        continue;
      }
      break;
    }
    return p;
  };

  while (i < len) {
    if (/\s/.test(prod[i])) {
      i += 1;
      continue;
    }
    if (prod[i] === '/' && (prod[i + 1] === '/' || prod[i + 1] === '*')) {
      i = skipRustStringOrComment(prod, i);
      continue;
    }
    if (prod[i] === '#' && prod[i + 1] === '[') {
      const endBracket = readBalancedRustGroup(prod, i + 1, '[', ']');
      if (endBracket > i) {
        const inner = prod.slice(i + 2, endBracket).trim();
        if (inner.startsWith('ts(') && inner.endsWith(')')) {
          pendingTs.push(inner.slice(3, -1));
        } else {
          const cfgTs = /^cfg_attr\s*\([^,]+,\s*ts\(([\s\S]*)\)\s*\)$/.exec(inner);
          if (cfgTs) pendingTs.push(cfgTs[1]);
        }
        i = endBracket + 1;
        continue;
      }
    }
    if (prod[i] === '#' && prod[i + 1] === '!' && prod[i + 2] === '[') {
      const endBracket = readBalancedRustGroup(prod, i + 2, '[', ']');
      i = endBracket > i ? endBracket + 1 : i + 3;
      continue;
    }
    if (
      prod.startsWith('pub', i) &&
      (i === 0 || !/[A-Za-z0-9_]/.test(prod[i - 1])) &&
      !/[A-Za-z0-9_]/.test(prod[i + 3] || '')
    ) {
      let j = skipWsComments(i + 3);
      if (prod[j] === '(') {
        const closeVis = readBalancedRustGroup(prod, j, '(', ')');
        if (closeVis > j) j = skipWsComments(closeVis + 1);
      }
      const kindMatch = /^(struct|enum|type)\b/.exec(prod.slice(j));
      if (kindMatch) {
        j = skipWsComments(j + kindMatch[1].length);
        const identMatch = /^([A-Za-z_][A-Za-z0-9_]*)/.exec(prod.slice(j));
        if (identMatch) {
          if (pendingTs.length > 0) {
            const combined = pendingTs.join(', ');
            if (/\bexport\b/.test(combined)) {
              const exportTo = /export_to\s*=\s*"([^"]+)"/.exec(combined);
              const rename = /\brename\s*=\s*"([^"]+)"/.exec(combined);
              if (exportTo && exportTo[1].endsWith('.ts')) {
                exported.add(path.basename(exportTo[1], '.ts'));
              } else if (rename) {
                exported.add(rename[1]);
              } else {
                exported.add(identMatch[1]);
              }
            }
          }
          pendingTs = [];
          i = j + identMatch[1].length;
          continue;
        }
      }
      pendingTs = [];
      i += 3;
      continue;
    }
    const skipped = skipRustStringOrComment(prod, i);
    if (skipped > i) {
      pendingTs = [];
      i = skipped;
      continue;
    }
    if (/[A-Za-z_]/.test(prod[i])) {
      while (i < len && /[A-Za-z0-9_]/.test(prod[i])) i += 1;
      pendingTs = [];
      continue;
    }
    pendingTs = [];
    i += 1;
  }
  return exported;
}

// Check 1: web-host-import-purity
function checkWebHostImportPurity(repoRoot) {
  const srcRoot = path.join(repoRoot, 'apps/web/src');
  const hostDir = path.join(srcRoot, 'host');
  const files = walkFiles(hostDir, (f) => /\.(ts|tsx)$/.test(f)).sort();
  const failures = [];
  const forbiddenRes = [
    /^services\/apiClient(?:\.[a-z]+)?$/i,
    /^services\/pluginApiClients(?:\.[a-z]+)?$/i,
    /^stores(?:\/|$)/,
    /^plugins\/(?!packages(?:\/|$))/,
  ];
  const importRe =
    /(?:\b(?:import|export)\s+(?:type\s+)?(?:[\s\S]*?\s+from\s+)?|\bimport\s*\(\s*)(['"])([^'"]+)\1/g;

  for (const file of files) {
    const raw = fs.readFileSync(file, 'utf8');
    const stripped = stripSlashComments(raw);
    for (const m of stripped.matchAll(importRe)) {
      const spec = m[2];
      let resolved = null;
      if (spec.startsWith('@/')) {
        resolved = spec.slice(2);
      } else if (spec.startsWith('./') || spec.startsWith('../')) {
        const abs = path.resolve(path.dirname(file), spec);
        resolved = path.relative(srcRoot, abs).split(path.sep).join('/');
      }
      if (!resolved) continue;
      if (forbiddenRes.some((re) => re.test(resolved))) {
        const line = lineNumberAt(raw, m.index);
        failures.push(`${relPath(repoRoot, file)}:${line} forbidden host import '${spec}' (-> ${resolved})`);
      }
    }
  }
  return {
    ok: failures.length === 0,
    summary: `${files.length} files scanned in apps/web/src/host/`,
    failures,
  };
}

// Check 2: api-zero-core-dep
function checkApiZeroCoreDep(repoRoot) {
  const failures = [];
  const cargoToml = path.join(repoRoot, 'crates/api/Cargo.toml');
  if (fs.existsSync(cargoToml)) {
    const lines = fs.readFileSync(cargoToml, 'utf8').split(/\r?\n/);
    let inDepSection = false;
    lines.forEach((rawLine, idx) => {
      const line = rawLine.replace(/#.*$/, '').trim();
      if (!line) return;
      if (/^\[/.test(line)) {
        inDepSection = /dependencies\]/i.test(line);
        return;
      }
      if (
        (inDepSection && /^agistack-core\s*=/.test(line)) ||
        /package\s*=\s*"agistack-core"/.test(line)
      ) {
        failures.push(`crates/api/Cargo.toml:${idx + 1} forbidden dependency on agistack-core`);
      }
    });
  } else {
    failures.push('crates/api/Cargo.toml not found');
  }

  const rsFiles = walkFiles(path.join(repoRoot, 'crates/api/src'), (f) => f.endsWith('.rs')).sort();
  for (const file of rsFiles) {
    const raw = fs.readFileSync(file, 'utf8');
    const stripped = stripSlashComments(raw);
    for (const m of stripped.matchAll(/\bagistack_core\b/g)) {
      const line = lineNumberAt(raw, m.index);
      failures.push(`${relPath(repoRoot, file)}:${line} forbidden reference to agistack_core`);
    }
  }
  return {
    ok: failures.length === 0,
    summary: `crates/api/Cargo.toml + ${rsFiles.length} Rust files scanned`,
    failures,
  };
}

// Check 3: generated-dto-parity (complements `make check-export-ts` 2-pass Rust export check)
function checkGeneratedDtoParity(repoRoot) {
  const failures = [];
  const genDirs = [
    path.join(repoRoot, 'packages/plugin-contracts/src/generated'),
    path.join(repoRoot, 'packages/admin-contracts/src/generated'),
  ];
  const pluginsRoot = path.join(repoRoot, 'plugins');
  if (fs.existsSync(pluginsRoot)) {
    for (const entry of fs.readdirSync(pluginsRoot, { withFileTypes: true })) {
      if (!entry.isDirectory()) continue;
      const d = path.join(pluginsRoot, entry.name, 'contracts/src/generated');
      if (fs.existsSync(d)) genDirs.push(d);
    }
  }

  let tsCount = 0;
  for (const genDir of genDirs) {
    if (!fs.existsSync(genDir)) {
      failures.push(`missing generated directory: ${relPath(repoRoot, genDir)}`);
      continue;
    }
    const files = fs.readdirSync(genDir).filter((f) => f.endsWith('.ts') && f !== 'index.ts');
    for (const f of files) {
      tsCount += 1;
      const full = path.join(genDir, f);
      const head = fs.readFileSync(full, 'utf8').slice(0, 200);
      if (!head.includes('ts-rs')) {
        failures.push(`hand-written file in generated dir: ${relPath(repoRoot, full)}`);
      }
    }
  }

  const wireFile = path.join(repoRoot, 'packages/plugin-contracts/src/generated/ServerWireFrame.ts');
  const expectedWire = ['error', 'projection', 'session_event', 'stream_frame'];
  if (!fs.existsSync(wireFile)) {
    failures.push('missing packages/plugin-contracts/src/generated/ServerWireFrame.ts');
  } else {
    const wireText = fs.readFileSync(wireFile, 'utf8');
    const foundWire = [...new Set([...wireText.matchAll(/"wire"\s*:\s*"([^"]+)"/g)].map((m) => m[1]))].sort();
    if (JSON.stringify(foundWire) !== JSON.stringify(expectedWire)) {
      failures.push(
        `ServerWireFrame.ts wire variants mismatch: expected [${expectedWire.join(', ')}], got [${foundWire.join(', ')}]`,
      );
    }
  }

  return {
    ok: failures.length === 0,
    summary: `${tsCount} ts-rs generated DTOs across ${genDirs.length} packages; 4 canonical wire variants`,
    failures,
  };
}

// Check 4: max-file-loc-800
function checkMaxFileLoc800(repoRoot) {
  const targets = [
    ...walkFiles(path.join(repoRoot, 'crates'), (f) => f.endsWith('.rs')),
    ...walkFiles(path.join(repoRoot, 'apps'), (f) => /\.(rs|ts|tsx|js|mjs|cjs|css)$/.test(f)),
    ...walkFiles(path.join(repoRoot, 'plugins'), (f) => /\.(rs|ts|tsx|js|mjs|cjs|css)$/.test(f)),
    ...walkFiles(path.join(repoRoot, 'packages'), (f) => /\.(rs|ts|tsx|js|mjs|cjs|css)$/.test(f)),
    ...walkFiles(path.join(repoRoot, 'scripts'), (f) => /\.(js|mjs|cjs|ts)$/.test(f)),
    ...walkFiles(path.join(repoRoot, 'tests'), (f) => /\.(rs|js|mjs|cjs|ts)$/.test(f)),
  ].sort();

  const failures = [];
  let maxLoc = 0;
  for (const file of targets) {
    const lines = wcLineCount(fs.readFileSync(file, 'utf8'));
    if (lines > maxLoc) maxLoc = lines;
    if (lines > 800) {
      failures.push(`${relPath(repoRoot, file)} has ${lines} LoC (max 800)`);
    }
  }
  return {
    ok: failures.length === 0,
    summary: `${targets.length} source files scanned (max ${maxLoc} LoC, limit 800)`,
    failures,
  };
}

// Check 6: zero-clippy-exemptions
function checkZeroClippyExemptions(repoRoot) {
  const failures = [];
  const configFiles = [
    path.join(repoRoot, 'Makefile'),
    ...walkFiles(path.join(repoRoot, '.github/workflows'), (f) => /\.ya?ml$/.test(f)),
  ].filter((f) => fs.existsSync(f));

  const cliAllowRe = /-A\s+clippy::[A-Za-z0-9_]+/;
  for (const file of configFiles) {
    const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
    lines.forEach((line, idx) => {
      if (cliAllowRe.test(line)) {
        failures.push(`${relPath(repoRoot, file)}:${idx + 1} forbidden clippy flag: ${line.trim()}`);
      }
    });
  }

  const rsFiles = [
    ...walkFiles(path.join(repoRoot, 'crates'), (f) => f.endsWith('.rs')),
    ...walkFiles(path.join(repoRoot, 'apps'), (f) => f.endsWith('.rs')),
    ...walkFiles(path.join(repoRoot, 'plugins'), (f) => f.endsWith('.rs')),
    ...walkFiles(path.join(repoRoot, 'tests'), (f) => f.endsWith('.rs')),
  ].sort();

  const rustAllowRe = /#!?\s*\[\s*allow\s*\([^)]*\bclippy::await_holding_lock\b[^)]*\)\s*\]/g;
  for (const file of rsFiles) {
    const content = fs.readFileSync(file, 'utf8');
    for (const m of content.matchAll(rustAllowRe)) {
      failures.push(`${relPath(repoRoot, file)}:${lineNumberAt(content, m.index)} forbidden ${m[0].trim()}`);
    }
  }
  return {
    ok: failures.length === 0,
    summary: `${configFiles.length} CI/build files + ${rsFiles.length} Rust files scanned`,
    failures,
  };
}

// Check 7: zero-os-keychain-deps
function checkZeroOsKeychainDeps(repoRoot) {
  const failures = [];
  const cargoTomls = [
    path.join(repoRoot, 'Cargo.toml'),
    ...walkFiles(path.join(repoRoot, 'crates'), (f) => path.basename(f) === 'Cargo.toml'),
    ...walkFiles(path.join(repoRoot, 'apps'), (f) => path.basename(f) === 'Cargo.toml'),
    ...walkFiles(path.join(repoRoot, 'plugins'), (f) => path.basename(f) === 'Cargo.toml'),
    ...walkFiles(path.join(repoRoot, 'tests'), (f) => path.basename(f) === 'Cargo.toml'),
  ].filter((f) => fs.existsSync(f));

  const forbiddenCargo = ['keyring', 'secret-service', 'keytar', 'oo7', 'security-framework'];
  const cargoRe = new RegExp(`(?:^|\\s)(?:${forbiddenCargo.join('|')})\\s*=|package\\s*=\\s*"(?:${forbiddenCargo.join('|')})"`);
  for (const file of cargoTomls) {
    const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
    lines.forEach((rawLine, idx) => {
      const line = rawLine.replace(/#.*$/, '').trim();
      if (cargoRe.test(line)) {
        failures.push(`${relPath(repoRoot, file)}:${idx + 1} forbidden OS keychain dep: ${line}`);
      }
    });
  }

  const cargoLock = path.join(repoRoot, 'Cargo.lock');
  if (fs.existsSync(cargoLock)) {
    const lines = fs.readFileSync(cargoLock, 'utf8').split(/\r?\n/);
    const lockRe = /^name\s*=\s*"(keyring|secret-service|keytar|oo7)"/;
    lines.forEach((line, idx) => {
      if (lockRe.test(line.trim())) {
        failures.push(`Cargo.lock:${idx + 1} forbidden OS keychain package: ${line.trim()}`);
      }
    });
  }

  const pkgJsons = [
    ...walkFiles(path.join(repoRoot, 'apps'), (f) => path.basename(f) === 'package.json'),
    ...walkFiles(path.join(repoRoot, 'packages'), (f) => path.basename(f) === 'package.json'),
    ...walkFiles(path.join(repoRoot, 'plugins'), (f) => path.basename(f) === 'package.json'),
  ];
  const forbiddenNpm = ['keyring', 'secret-service', 'keytar', 'oo7'];
  for (const file of pkgJsons) {
    const pkg = JSON.parse(fs.readFileSync(file, 'utf8'));
    for (const sec of ['dependencies', 'devDependencies', 'optionalDependencies', 'peerDependencies']) {
      const deps = pkg[sec] || {};
      for (const name of Object.keys(deps)) {
        if (forbiddenNpm.includes(name)) {
          failures.push(`${relPath(repoRoot, file)} forbidden npm keychain dep '${name}' in ${sec}`);
        }
      }
    }
  }
  return {
    ok: failures.length === 0,
    summary: `${cargoTomls.length} Cargo.toml + Cargo.lock + ${pkgJsons.length} package.json scanned`,
    failures,
  };
}

// Check 8: zero-emojis
function checkZeroEmojis(repoRoot) {
  const textExtRe = /\.(rs|ts|tsx|js|jsx|mjs|cjs|css|html|md|yml|yaml|toml|json|sh|tpl|txt)$/;
  const candidates = [];

  for (const dir of ['crates', 'apps', 'plugins', 'packages', 'scripts', 'tests', 'profiles', 'schemas', '.github', 'docs', 'charts', 'deploy']) {
    const full = path.join(repoRoot, dir);
    if (fs.existsSync(full)) {
      walkFiles(full, (f) => textExtRe.test(f), candidates);
    }
  }
  if (fs.existsSync(repoRoot)) {
    for (const entry of fs.readdirSync(repoRoot, { withFileTypes: true })) {
      if (entry.isSymbolicLink() || entry.isDirectory()) continue;
      if (entry.name === 'Makefile' || textExtRe.test(entry.name)) {
        candidates.push(path.join(repoRoot, entry.name));
      }
    }
  }

  const files = [...new Set(candidates)].sort();
  const emojiRe = /\p{Emoji_Presentation}/gu;
  const failures = [];
  for (const file of files) {
    const content = fs.readFileSync(file, 'utf8');
    emojiRe.lastIndex = 0;
    let m;
    while ((m = emojiRe.exec(content)) !== null) {
      const line = lineNumberAt(content, m.index);
      const cp = m[0].codePointAt(0).toString(16).toUpperCase();
      failures.push(`${relPath(repoRoot, file)}:${line} literal emoji U+${cp}`);
    }
  }
  return {
    ok: failures.length === 0,
    summary: `${files.length} source/config/doc files scanned`,
    failures,
  };
}

function main() {
  const { repoRoot } = parseArgs(process.argv.slice(2));
  const checks = [
    ['web-host-import-purity', () => checkWebHostImportPurity(repoRoot)],
    ['api-zero-core-dep', () => checkApiZeroCoreDep(repoRoot)],
    ['generated-dto-parity', () => checkGeneratedDtoParity(repoRoot)],
    ['max-file-loc-800', () => checkMaxFileLoc800(repoRoot)],
    ['css-architectural-hygiene', () => checkCssHygiene(repoRoot)],
    ['zero-clippy-exemptions', () => checkZeroClippyExemptions(repoRoot)],
    ['zero-os-keychain-deps', () => checkZeroOsKeychainDeps(repoRoot)],
    ['zero-emojis', () => checkZeroEmojis(repoRoot)],
  ];

  let failedChecks = 0;
  let totalFailures = 0;

  for (const [name, fn] of checks) {
    const result = fn();
    if (result.ok) {
      console.log(`[PASS] ${name}: ${result.summary}`);
    } else {
      failedChecks += 1;
      totalFailures += result.failures.length;
      console.error(`[FAIL] ${name}: ${result.failures.length} violation(s) (${result.summary})`);
      for (const f of result.failures) {
        console.error(`  - ${f}`);
      }
    }
  }

  if (failedChecks > 0) {
    console.error(`\nArchitectural constraint check FAILED: ${failedChecks}/${checks.length} checks failed (${totalFailures} total violations).`);
    process.exit(1);
  }
  console.log(`\nArchitectural constraint check PASSED: ${checks.length}/${checks.length} checks passed.`);
}

main();
