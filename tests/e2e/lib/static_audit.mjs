import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { cargoMetadata } from '../../../scripts/plugin-workspace.mjs';
import {
  escapeRegExp,
  extractRustTsExportsFromSource,
  findMatchingDelimiter,
  lineNumberAt,
  stripJsComments,
  stripRustCfgTestItems,
  stripTomlComment,
} from './source_parsers.mjs';

export { stripJsComments };

const IGNORED_HELPER_CALLS = new Set([
  'if', 'for', 'while', 'switch', 'catch', 'function', 'return', 'typeof', 'new', 'await',
  'async', 'import', 'require', 'Promise', 'Error', 'Set', 'Map', 'Array', 'Object',
  'String', 'Number', 'Boolean', 'RegExp', 'URL', 'Math', 'JSON', 'Date',
]);

export function walkFiles(rootDir, predicate = () => true) {
  const results = [];
  if (!fs.existsSync(rootDir)) return results;

  function visit(currentDir) {
    const entries = fs.readdirSync(currentDir, { withFileTypes: true });
    for (const entry of entries) {
      if (entry.name === 'node_modules' || entry.name === 'target' || entry.name === '.git') {
        continue;
      }
      const fullPath = path.join(currentDir, entry.name);
      if (entry.isDirectory()) {
        visit(fullPath);
      } else if (entry.isFile() && predicate(fullPath, entry.name)) {
        results.push(fullPath);
      }
    }
  }

  visit(rootDir);
  results.sort();
  return results;
}

export function findWebHostImportViolations(repoRoot) {
  const hostDir = path.join(repoRoot, 'apps/web/src/host');
  const webSrcDir = path.join(repoRoot, 'apps/web/src');
  const files = walkFiles(hostDir, (p) => /\.(ts|tsx)$/.test(p));
  const forbiddenTargets = [
    /^services\/apiClient(?:\.[a-z]+)?$/i,
    /^services\/pluginApiClients(?:\.[a-z]+)?$/i,
    /^stores(?:\/|$)/,
  ];
  const importSpecRe =
    /(?:\b(?:import|export)\b[^;'"]*?\bfrom\s*|\bimport\s*\(\s*|\bimport\s+)(['"])([^'"]+)\1/g;

  const violations = [];
  for (const file of files) {
    const rel = path.relative(repoRoot, file);
    const raw = fs.readFileSync(file, 'utf8');
    const stripped = stripJsComments(raw);
    const rawLines = raw.split(/\r?\n/);

    importSpecRe.lastIndex = 0;
    let match;
    while ((match = importSpecRe.exec(stripped)) !== null) {
      const spec = match[2];
      let normalized = null;
      if (spec.startsWith('@/')) {
        normalized = spec.slice(2).replace(/\\/g, '/');
      } else if (spec.startsWith('.')) {
        normalized = path
          .relative(webSrcDir, path.resolve(path.dirname(file), spec))
          .replace(/\\/g, '/');
      }
      if (!normalized) continue;
      if (forbiddenTargets.some((re) => re.test(normalized))) {
        const lineNum = lineNumberAt(stripped, match.index);
        violations.push({
          file: rel,
          line: lineNum,
          specifier: spec,
          text: (rawLines[lineNum - 1] || '').trim(),
        });
      }
    }
  }
  return { checkedFiles: files.length, violations };
}

export function hasCargoDependency(cargoTomlPath, depName) {
  const content = fs.readFileSync(cargoTomlPath, 'utf8');
  const lines = content.split(/\r?\n/);
  const escaped = escapeRegExp(depName);
  const subtableMatchRe = new RegExp(
    `(?:\\[|\\.)(?:dev-|build-)?dependencies\\.(?:['"])?${escaped}(?:['"])?\\]$`,
  );
  const anyDepSectionRe = /(?:\[|\.)(?:dev-|build-)?dependencies(?:\.[^\]]+)?\]$/;
  const depKeyRe = new RegExp(`^\\s*(?:['"])?${escaped}(?:['"])?\\s*(?:=|\\.)`);
  const pkgAliasRe = new RegExp(`\\bpackage\\s*=\\s*['"]${escaped}['"]`);

  let inDepSection = false;
  for (const rawLine of lines) {
    const line = stripTomlComment(rawLine).trim();
    if (!line) continue;
    if (line.startsWith('[')) {
      if (subtableMatchRe.test(line)) {
        return true;
      }
      inDepSection = anyDepSectionRe.test(line);
      continue;
    }
    if (inDepSection && (depKeyRe.test(line) || pkgAliasRe.test(line))) {
      return true;
    }
  }
  return false;
}

export function rustTsProjects(repoRoot) {
  const metadata = cargoMetadata(repoRoot);
  return metadata.packages
    .filter((pkg) => metadata.workspace_members.includes(pkg.id)
      && pkg.dependencies.some((dep) => dep.name === 'ts-rs'))
    .map(({ name, manifest_path }) => ({
      name,
      dir: path.relative(metadata.workspace_root, path.dirname(manifest_path)),
    }));
}

// Bot DTOs and recovery enums also use macro_rules! wrappers. Discover these
// within each crate so the wrappers work in child modules without a name list.
function exportMacros(sources) {
  const macros = new Set();
  for (const source of sources) {
    for (const match of source.matchAll(/^\s*macro_rules!\s*(\w+)\s*\{/gm)) {
      const start = match.index + match[0].length - 1;
      const body = source.slice(start, findMatchingDelimiter(source, start, '{', '}'));
      if (/#\[ts\([^)]*\bexport\b/.test(body) && /\b(?:struct|enum)\s+\$\w+/.test(body)) {
        macros.add(match[1]);
      }
    }
  }
  return macros;
}

export function extractRustTsExportNames(repoRoot, projects = rustTsProjects(repoRoot)) {
  const owners = new Map();
  for (const { dir } of projects) {
    const files = walkFiles(path.join(repoRoot, dir, 'src'), (p) => p.endsWith('.rs'));
    const sources = files.map((f) => stripRustCfgTestItems(fs.readFileSync(f, 'utf8')));
    const macros = exportMacros(sources);
    sources.forEach((source, i) => {
      const names = [...extractRustTsExportsFromSource(source)];
      for (const match of source.matchAll(/^\s*(\w+)!\s*\(\s*(\w+)\s*\{/gm)) {
        if (macros.has(match[1])) names.push(match[2]);
      }
      for (const name of names) {
        if (owners.has(name)) {
          throw new Error('Duplicate DTO ' + name + ' in ' + owners.get(name) + ' and ' + files[i]);
        }
        owners.set(name, files[i]);
      }
    });
  }
  return [...owners.keys()].sort();
}

export function auditGeneratedDtos(repoRoot) {
  const genDir = path.join(repoRoot, 'packages/plugin-contracts/src/generated');
  const adminGenDir = path.join(repoRoot, 'packages/admin-contracts/src/generated');
  const plugins = path.join(repoRoot, 'plugins');
  const dirs = [genDir, adminGenDir, ...(fs.existsSync(plugins) ? fs.readdirSync(plugins) : [])
    .map((id) => path.join(plugins, id, 'contracts/src/generated'))];
  const tsFiles = dirs.flatMap((dir) => fs.existsSync(dir) ? fs.readdirSync(dir) : [])
    .filter((f) => f.endsWith('.ts'))
    .map((f) => path.basename(f, '.ts'))
    .sort();
  if (tsFiles.length !== new Set(tsFiles).size) throw new Error('Duplicate generated DTO');
  const rustExports = extractRustTsExportNames(repoRoot);
  const rustSet = new Set(rustExports);
  const tsSet = new Set(tsFiles);

  const orphanTsFiles = tsFiles.filter((name) => !rustSet.has(name));
  const missingTsFiles = rustExports.filter((name) => !tsSet.has(name));

  const serverWirePath = path.join(genDir, 'ServerWireFrame.ts');
  const serverWireText = fs.existsSync(serverWirePath)
    ? fs.readFileSync(serverWirePath, 'utf8')
    : '';
  const wireVariants = [];
  const wireRe = /"wire":\s*"([^"]+)"/g;
  let wm;
  while ((wm = wireRe.exec(serverWireText)) !== null) {
    wireVariants.push(wm[1]);
  }

  return {
    tsCount: tsFiles.length,
    rustExportCount: rustExports.length,
    orphanTsFiles,
    missingTsFiles,
    hasWorkflowStepOutcomeZombie: tsSet.has('WorkflowStepOutcomeDto'),
    serverWireVariants: [...new Set(wireVariants)].sort(),
  };
}

export function measureWebBundleGzip(repoRoot) {
  const assetsDir = path.join(repoRoot, 'apps/web/dist/assets');
  if (!fs.existsSync(assetsDir)) {
    return { exists: false, files: [], totalRawBytes: 0, totalGzipBytes: 0 };
  }
  const jsFiles = fs
    .readdirSync(assetsDir)
    .filter((f) => f.endsWith('.js'))
    .sort();

  let totalRawBytes = 0;
  let totalGzipBytes = 0;
  for (const name of jsFiles) {
    const buf = fs.readFileSync(path.join(assetsDir, name));
    totalRawBytes += buf.length;
    totalGzipBytes += zlib.gzipSync(buf).length;
  }

  return {
    exists: jsFiles.length > 0,
    files: jsFiles,
    totalRawBytes,
    totalGzipBytes,
  };
}

export function auditKeychainDependencies(repoRoot) {
  const forbiddenEverywhere = ['keyring', 'secret-service', 'keytar', 'oo7'];
  const findings = [];

  const tomlPaths = [
    path.join(repoRoot, 'Cargo.toml'),
    ...['crates', 'apps', 'tests', 'plugins', 'packages'].flatMap((dir) =>
      walkFiles(path.join(repoRoot, dir), (_p, n) => n === 'Cargo.toml')),
  ].filter((p) => fs.existsSync(p));

  for (const tomlPath of tomlPaths) {
    const rel = path.relative(repoRoot, tomlPath);
    for (const dep of [...forbiddenEverywhere, 'security-framework']) {
      if (hasCargoDependency(tomlPath, dep)) {
        findings.push({ file: rel, dependency: dep });
      }
    }
  }

  const cargoLockPath = path.join(repoRoot, 'Cargo.lock');
  if (fs.existsSync(cargoLockPath)) {
    const lockText = fs.readFileSync(cargoLockPath, 'utf8');
    for (const dep of forbiddenEverywhere) {
      const pkgRe = new RegExp(`^name\\s*=\\s*"${escapeRegExp(dep)}"`, 'm');
      if (pkgRe.test(lockText)) {
        findings.push({ file: 'Cargo.lock', dependency: dep });
      }
    }
  }

  const pkgJsonPaths = [
    path.join(repoRoot, 'package.json'),
    ...['apps', 'plugins', 'packages'].flatMap((dir) =>
      walkFiles(path.join(repoRoot, dir), (_p, n) => n === 'package.json')),
  ].filter((p) => fs.existsSync(p));

  for (const pkgPath of pkgJsonPaths) {
    const rel = path.relative(repoRoot, pkgPath);
    const pkg = JSON.parse(fs.readFileSync(pkgPath, 'utf8'));
    const allDeps = {
      ...(pkg.dependencies || {}),
      ...(pkg.devDependencies || {}),
      ...(pkg.optionalDependencies || {}),
      ...(pkg.peerDependencies || {}),
    };
    for (const dep of forbiddenEverywhere) {
      if (Object.prototype.hasOwnProperty.call(allDeps, dep)) {
        findings.push({ file: rel, dependency: dep });
      }
    }
  }

  return { checkedCargoTomls: tomlPaths.length, findings };
}

const TS_TYPE_CONTINUATION_KEYWORDS = new Set([
  'is', 'extends', 'keyof', 'typeof', 'readonly', 'unique', 'asserts', 'infer', 'new', 'abstract',
]);

function skipQuotedTypeLiteral(src, startIdx) {
  const quote = src[startIdx];
  const len = src.length;
  let i = startIdx + 1;
  if (quote === '`') {
    const braceDepths = [];
    while (i < len) {
      const c = src[i];
      if (braceDepths.length === 0) {
        if (c === '\\' && i + 1 < len) {
          i += 2;
          continue;
        }
        if (c === '$' && i + 1 < len && src[i + 1] === '{') {
          braceDepths.push(1);
          i += 2;
          continue;
        }
        i += 1;
        if (c === '`') return i;
      } else if (c === "'" || c === '"' || c === '`') {
        i = skipQuotedTypeLiteral(src, i);
      } else if (c === '{') {
        braceDepths[braceDepths.length - 1] += 1;
        i += 1;
      } else if (c === '}') {
        braceDepths[braceDepths.length - 1] -= 1;
        if (braceDepths[braceDepths.length - 1] === 0) braceDepths.pop();
        i += 1;
      } else {
        i += 1;
      }
    }
    return len;
  }
  while (i < len) {
    if (src[i] === '\\' && i + 1 < len) {
      i += 2;
      continue;
    }
    if (src[i] === quote) return i + 1;
    i += 1;
  }
  return len;
}

function findMatchingTypeAngle(src, openIdx) {
  let depth = 0;
  let i = openIdx;
  const len = src.length;
  while (i < len) {
    const ch = src[i];
    const next = i + 1 < len ? src[i + 1] : '';
    if (ch === "'" || ch === '"' || ch === '`') {
      i = skipQuotedTypeLiteral(src, i);
      continue;
    }
    if (ch === '=' && next === '>') {
      i += 2;
      continue;
    }
    if (ch === '(' || ch === '[' || ch === '{') {
      const closeCh = ch === '(' ? ')' : ch === '[' ? ']' : '}';
      const closeIdx = findMatchingDelimiter(src, i, ch, closeCh);
      if (closeIdx < 0) return -1;
      i = closeIdx + 1;
      continue;
    }
    if (ch === '<') {
      depth += 1;
      i += 1;
      continue;
    }
    if (ch === '>') {
      depth -= 1;
      if (depth === 0) return i;
      i += 1;
      continue;
    }
    i += 1;
  }
  return -1;
}

function findFunctionBodyBrace(src, afterCloseParenIdx) {
  const len = src.length;
  let j = afterCloseParenIdx;
  while (j < len && /\s/.test(src[j])) j += 1;
  if (j >= len) return -1;
  if (src[j] === '{') return j;
  if (src[j] !== ':') return -1;

  j += 1;
  let expectingType = true;
  while (j < len) {
    if (/\s/.test(src[j])) {
      j += 1;
      continue;
    }
    const ch = src[j];
    const next = j + 1 < len ? src[j + 1] : '';

    if (ch === ';') return -1;

    if (ch === '{') {
      if (!expectingType) return j;
      const closeBrace = findMatchingDelimiter(src, j, '{', '}');
      if (closeBrace < 0) return -1;
      j = closeBrace + 1;
      expectingType = false;
      continue;
    }

    if (ch === '(' || ch === '[') {
      const closeCh = ch === '(' ? ')' : ']';
      const closeGroup = findMatchingDelimiter(src, j, ch, closeCh);
      if (closeGroup < 0) return -1;
      j = closeGroup + 1;
      expectingType = false;
      continue;
    }

    if (ch === '<') {
      const closeAngle = findMatchingTypeAngle(src, j);
      if (closeAngle < 0) return -1;
      j = closeAngle + 1;
      expectingType = false;
      continue;
    }

    if (ch === "'" || ch === '"' || ch === '`') {
      j = skipQuotedTypeLiteral(src, j);
      expectingType = false;
      continue;
    }

    if (ch === '=' && next === '>') {
      j += 2;
      expectingType = true;
      continue;
    }

    if (ch === ':' || ch === '|' || ch === '&' || ch === '?' || ch === ',') {
      j += 1;
      expectingType = true;
      continue;
    }

    if (ch === '.' || ch === '-') {
      j += 1;
      continue;
    }

    if (/[A-Za-z_$]/.test(ch)) {
      const start = j;
      j += 1;
      while (j < len && /[A-Za-z0-9_$]/.test(src[j])) j += 1;
      const word = src.slice(start, j);
      expectingType = TS_TYPE_CONTINUATION_KEYWORDS.has(word);
      continue;
    }

    if (/[0-9]/.test(ch)) {
      j += 1;
      while (j < len && /[0-9A-Za-z_.]/.test(src[j])) j += 1;
      expectingType = false;
      continue;
    }

    return -1;
  }
  return -1;
}

function findArrowToken(src, afterCloseParenIdx) {
  const len = src.length;
  let j = afterCloseParenIdx;
  while (j < len && /\s/.test(src[j])) j += 1;
  if (j >= len) return -1;
  if (src[j] === '=' && src[j + 1] === '>') return j;
  if (src[j] !== ':') return -1;

  j += 1;
  while (j < len) {
    const ch = src[j];
    const next = j + 1 < len ? src[j + 1] : '';
    if (ch === ';') return -1;
    if (ch === '=' && next === '>') return j;
    if (ch === "'" || ch === '"' || ch === '`') {
      j = skipQuotedTypeLiteral(src, j);
      continue;
    }
    if (ch === '(' || ch === '[' || ch === '{') {
      const closeCh = ch === '(' ? ')' : ch === '[' ? ']' : '}';
      const closeGroup = findMatchingDelimiter(src, j, ch, closeCh);
      if (closeGroup < 0) return -1;
      j = closeGroup + 1;
      continue;
    }
    if (ch === '<') {
      const closeAngle = findMatchingTypeAngle(src, j);
      if (closeAngle < 0) return -1;
      j = closeAngle + 1;
      continue;
    }
    j += 1;
  }
  return -1;
}

function extractHelperBody(src, name) {
  const escaped = escapeRegExp(name);
  const fnRe = new RegExp(`(?:export\\s+)?(?:async\\s+)?function\\s+${escaped}\\b`, 'g');
  let fnMatch;
  while ((fnMatch = fnRe.exec(src)) !== null) {
    let k = fnMatch.index + fnMatch[0].length;
    while (k < src.length && /\s/.test(src[k])) k += 1;
    if (src[k] === '<') {
      const closeAngle = findMatchingTypeAngle(src, k);
      if (closeAngle < 0) continue;
      k = closeAngle + 1;
      while (k < src.length && /\s/.test(src[k])) k += 1;
    }
    if (src[k] !== '(') continue;
    const closeParen = findMatchingDelimiter(src, k, '(', ')');
    if (closeParen > k) {
      const braceIdx = findFunctionBodyBrace(src, closeParen + 1);
      if (braceIdx >= 0) {
        const closeBrace = findMatchingDelimiter(src, braceIdx, '{', '}');
        if (closeBrace > braceIdx) return src.slice(fnMatch.index, closeBrace + 1);
      }
    }
  }

  const arrowRe = new RegExp(
    `(?:export\\s+)?(?:const|let|var)\\s+${escaped}\\b(?:\\s*:[^=]+)?\\s*=\\s*(?:async\\s*)?\\(`,
    'g',
  );
  const arrowMatch = arrowRe.exec(src);
  if (arrowMatch) {
    const openParen = arrowMatch.index + arrowMatch[0].length - 1;
    const closeParen = findMatchingDelimiter(src, openParen, '(', ')');
    if (closeParen > openParen) {
      const arrowIdx = findArrowToken(src, closeParen + 1);
      if (arrowIdx >= 0) {
        let j = arrowIdx + 2;
        while (j < src.length && /\s/.test(src[j])) j += 1;
        if (src[j] === '{') {
          const closeBrace = findMatchingDelimiter(src, j, '{', '}');
          if (closeBrace > j) return src.slice(arrowMatch.index, closeBrace + 1);
        } else {
          const semi = src.indexOf(';', j);
          if (semi > j) return src.slice(arrowMatch.index, semi + 1);
        }
      }
    }
  }
  return null;
}

function extractElectronHandlerContext(combinedStripped, handlerSlice) {
  if (!handlerSlice) return '';
  const parts = [handlerSlice];
  const visited = new Set();
  let frontier = [handlerSlice];

  for (let depth = 0; depth < 3 && frontier.length > 0; depth += 1) {
    const nextFrontier = [];
    for (const chunk of frontier) {
      for (const m of chunk.matchAll(/\b([A-Za-z_$][A-Za-z0-9_$]*)\s*\(/g)) {
        const name = m[1];
        if (visited.has(name) || IGNORED_HELPER_CALLS.has(name)) continue;
        visited.add(name);
        const body = extractHelperBody(combinedStripped, name);
        if (body) {
          parts.push(body);
          nextFrontier.push(body);
        }
      }
      for (const m of chunk.matchAll(/\b([A-Z][A-Z0-9_]{2,})\b/g)) {
        const constName = m[1];
        if (visited.has(constName)) continue;
        visited.add(constName);
        const constRe = new RegExp(`(?:const|let|var)\\s+${escapeRegExp(constName)}\\b[^;]*;`);
        const constMatch = constRe.exec(combinedStripped);
        if (constMatch) parts.push(constMatch[0]);
      }
    }
    frontier = nextFrontier;
  }

  return parts.join('\n');
}

export function auditDesktopElectron(repoRoot) {
  const distDir = path.join(repoRoot, 'apps/desktop/dist');
  const electronDir = path.join(repoRoot, 'apps/desktop/electron');

  const expectedDist = ['main.js', 'preload.js', 'loginShellEnv.js', 'hostRecovery.js'];
  const presentDist = expectedDist.filter((f) => fs.existsSync(path.join(distDir, f)));
  const missingDist = expectedDist.filter((f) => !fs.existsSync(path.join(distDir, f)));

  const tsFiles = walkFiles(electronDir, (p) => p.endsWith('.ts'));
  const combinedSource = tsFiles.map((f) => fs.readFileSync(f, 'utf8')).join('\n');
  const mainSource = fs.existsSync(path.join(electronDir, 'main.ts'))
    ? fs.readFileSync(path.join(electronDir, 'main.ts'), 'utf8')
    : '';
  const preloadSource = fs.existsSync(path.join(electronDir, 'preload.ts'))
    ? fs.readFileSync(path.join(electronDir, 'preload.ts'), 'utf8')
    : '';

  const mainStripped = stripJsComments(mainSource);
  const preloadStripped = stripJsComments(preloadSource);
  const combinedStripped = stripJsComments(combinedSource);

  const ipcHandlers = [];
  const handleRe = /\bipcMain\.handle\s*\(/g;
  let match;
  while ((match = handleRe.exec(combinedStripped)) !== null) {
    const openParenIdx = match.index + match[0].length - 1;
    const closeParenIdx = findMatchingDelimiter(combinedStripped, openParenIdx, '(', ')');
    const slice =
      closeParenIdx > openParenIdx
        ? combinedStripped.slice(match.index, closeParenIdx + 1)
        : combinedStripped.slice(match.index);
    const channelMatch = /^ipcMain\.handle\s*\(\s*(['"`])([^'"`]+)\1/.exec(slice);
    const channel = channelMatch ? channelMatch[2] : '<dynamic>';
    const hasTrustedSender = /\bassertTrustedSender\s*\(/.test(slice);
    ipcHandlers.push({ channel, slice, hasTrustedSender });
  }

  const handlersWithoutTrustedSender = ipcHandlers
    .filter((h) => !h.hasTrustedSender)
    .map((h) => h.channel);

  const openInAppHandler = ipcHandlers.find((h) => h.channel === 'desktop:open-in-app');
  const revealPathHandler = ipcHandlers.find((h) => h.channel === 'desktop:reveal-path');
  const openInAppContext = extractElectronHandlerContext(
    combinedStripped,
    openInAppHandler?.slice || '',
  );
  const revealPathContext = extractElectronHandlerContext(
    combinedStripped,
    revealPathHandler?.slice || '',
  );

  const preloadBody = preloadStripped.replace(
    /\bimport\s+(?:type\s+)?[\s\S]*?\bfrom\s+['"][^'"]+['"]\s*;?/g,
    '',
  );
  const preloadExposesRawIpcRenderer =
    /:\s*ipcRenderer\b/.test(preloadBody) ||
    /\bexposeInMainWorld\s*\([^,]+,\s*ipcRenderer\b/.test(preloadBody) ||
    /\bipcRenderer\b(?!\s*\.(?:invoke|on|once|removeListener|off|send)\s*\()/.test(preloadBody);

  return {
    presentDist,
    missingDist,
    tsFiles: tsFiles.map((f) => path.relative(repoRoot, f)),
    mainSource,
    preloadSource,
    combinedSource,
    mainStripped,
    preloadStripped,
    combinedStripped,
    ipcHandlerCount: ipcHandlers.length,
    ipcHandlerChannels: ipcHandlers.map((h) => h.channel),
    handlersWithoutTrustedSender,
    preloadExposesRawIpcRenderer,
    hasOpenInAppHandler: Boolean(openInAppHandler),
    hasRevealPathHandler: Boolean(revealPathHandler),
    openInAppContext,
    revealPathContext,
  };
}

export function auditClippyExemptions(repoRoot) {
  const violations = [];
  const configTargets = [
    path.join(repoRoot, 'Makefile'),
    path.join(repoRoot, '.github/workflows/ci.yml'),
  ].filter((p) => fs.existsSync(p));

  const rustTargets = ['crates', 'apps', 'tests', 'plugins', 'packages'].flatMap((dir) =>
    walkFiles(path.join(repoRoot, dir), (p) => p.endsWith('.rs')));

  const cliAllowRe = /-A\s+clippy::[A-Za-z0-9_]+/;
  for (const file of configTargets) {
    const rel = path.relative(repoRoot, file);
    const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
    lines.forEach((line, idx) => {
      if (cliAllowRe.test(line)) {
        violations.push({ file: rel, line: idx + 1, text: line.trim() });
      }
    });
  }

  const rustAllowRe = /#!?\s*\[\s*allow\s*\([^)]*\bclippy::await_holding_lock\b[^)]*\)\s*\]/g;
  for (const file of rustTargets) {
    const rel = path.relative(repoRoot, file);
    const content = fs.readFileSync(file, 'utf8');
    rustAllowRe.lastIndex = 0;
    let m;
    while ((m = rustAllowRe.exec(content)) !== null) {
      violations.push({
        file: rel,
        line: lineNumberAt(content, m.index),
        text: m[0].replace(/\s+/g, ' ').trim(),
      });
    }
  }

  return { checkedFiles: configTargets.length + rustTargets.length, violations };
}

export function auditDocsAndSymlinks(repoRoot) {
  const symlinks = [
    { link: '.impeccable.md', expectedTarget: 'PRODUCT.md' },
    { link: 'CLAUDE.md', expectedTarget: 'AGENTS.md' },
    { link: 'GEMINI.md', expectedTarget: 'AGENTS.md' },
  ].map(({ link, expectedTarget }) => {
    const fullPath = path.join(repoRoot, link);
    const stat = fs.lstatSync(fullPath);
    const isSymlink = stat.isSymbolicLink();
    const target = isSymlink ? fs.readlinkSync(fullPath) : null;
    const resolvedExists = fs.existsSync(fullPath);
    return { link, expectedTarget, isSymlink, target, resolvedExists };
  });

  const productText = fs.readFileSync(path.join(repoRoot, 'PRODUCT.md'), 'utf8');
  const agentsText = fs.readFileSync(path.join(repoRoot, 'AGENTS.md'), 'utf8');

  const productForbidden = ['Python/FastAPI', 'OS credential-vault', 'Radix UI', '.omx/state']
    .filter((token) => productText.includes(token));
  const productRequiredMissing = ['agistack-host', 'ApplicationCredentialVault']
    .filter((token) => !productText.includes(token));

  const agentsForbidden = ['Argon2id'].filter((token) => agentsText.includes(token));
  const agentsRequiredMissing = ['browser-mcp', 'cua-mcp', 'ApplicationCredentialVault']
    .filter((token) => !agentsText.includes(token));

  return {
    symlinks,
    productForbidden,
    productRequiredMissing,
    agentsForbidden,
    agentsRequiredMissing,
  };
}

// Exercise the Rust graph and Web import checks against the real workspace.
// Make expands prerequisites for us. Verify that both CI entry points run the
// same non-writing contract check without regenerating every DTO in each tier.
export function runArchConstraintsGuard(repoRoot) {
  function make(...args) {
    const proc = spawnSync('make', args, {
      cwd: repoRoot,
      encoding: 'utf8',
      timeout: 120_000,
    });
    if (proc.error) throw proc.error;
    if (proc.status !== 0) {
      throw new Error('make ' + args.join(' ') + ' failed:\n' + proc.stdout + '\n' + proc.stderr);
    }
    return proc.stdout;
  }

  fs.accessSync(path.join(repoRoot, 'scripts/export-ts.mjs'), fs.constants.R_OK);
  for (const target of ['check-export-ts', 'test-rust', 'ci']) {
    const commands = make('-n', target);
    if (!/^node\s+scripts\/export-ts\.mjs\s+--check\s*$/m.test(commands)) {
      throw new Error('make ' + target + ' must check repeatable ts-rs exports');
    }
  }
  const boundaries = make('-n', 'check-plugins');
  if (!/^node\s+scripts\/plugin-workspace\.mjs\s*$/m.test(boundaries)
    || !/^pnpm\s+--filter\s+@agistack\/web\s+check:plugins\s*$/m.test(boundaries)) {
    throw new Error('make check-plugins must run both Rust and Web boundary checks');
  }
  make('check-plugins');
}
