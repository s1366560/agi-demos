// Pure Cargo [target.<spec>] cfg(...) evaluator and target-specific dependency merger.
// Used by dependency-graph.mjs so wasm_module and multi-platform MCP closures include
// applicable [target.'cfg(...)'.dependencies], [target.'cfg(...)'.build-dependencies],
// and inherited { workspace = true } specs from [workspace.dependencies].
import path from 'node:path';

function toPosix(p) {
  return p.split(path.sep).join('/');
}

export const WASM32_TARGET_PROFILE = Object.freeze({
  triple: 'wasm32-unknown-unknown',
  target_arch: 'wasm32',
  target_os: 'unknown',
  target_family: 'wasm',
  target_env: '',
  target_vendor: 'unknown',
  target_pointer_width: '32',
  unix: false,
  windows: false,
});

export const NATIVE_TARGET_PROFILES = Object.freeze([
  Object.freeze({
    triple: 'x86_64-unknown-linux-gnu',
    target_arch: 'x86_64',
    target_os: 'linux',
    target_family: 'unix',
    target_env: 'gnu',
    target_vendor: 'unknown',
    target_pointer_width: '64',
    unix: true,
    windows: false,
  }),
  Object.freeze({
    triple: 'aarch64-unknown-linux-gnu',
    target_arch: 'aarch64',
    target_os: 'linux',
    target_family: 'unix',
    target_env: 'gnu',
    target_vendor: 'unknown',
    target_pointer_width: '64',
    unix: true,
    windows: false,
  }),
  Object.freeze({
    triple: 'x86_64-apple-darwin',
    target_arch: 'x86_64',
    target_os: 'macos',
    target_family: 'unix',
    target_env: '',
    target_vendor: 'apple',
    target_pointer_width: '64',
    unix: true,
    windows: false,
  }),
  Object.freeze({
    triple: 'aarch64-apple-darwin',
    target_arch: 'aarch64',
    target_os: 'macos',
    target_family: 'unix',
    target_env: '',
    target_vendor: 'apple',
    target_pointer_width: '64',
    unix: true,
    windows: false,
  }),
  Object.freeze({
    triple: 'x86_64-pc-windows-msvc',
    target_arch: 'x86_64',
    target_os: 'windows',
    target_family: 'windows',
    target_env: 'msvc',
    target_vendor: 'pc',
    target_pointer_width: '64',
    unix: false,
    windows: true,
  }),
  Object.freeze({
    triple: 'aarch64-pc-windows-msvc',
    target_arch: 'aarch64',
    target_os: 'windows',
    target_family: 'windows',
    target_env: 'msvc',
    target_vendor: 'pc',
    target_pointer_width: '64',
    unix: false,
    windows: true,
  }),
]);

const KNOWN_KV_KEYS = new Set([
  'target_arch',
  'target_os',
  'target_family',
  'target_env',
  'target_vendor',
  'target_pointer_width',
]);

function tokenizeCfg(src) {
  const tokens = [];
  let i = 0;
  while (i < src.length) {
    const ch = src[i];
    if (/\s/.test(ch)) {
      i += 1;
      continue;
    }
    if (ch === '(' || ch === ')' || ch === ',' || ch === '=') {
      tokens.push({ type: ch, value: ch });
      i += 1;
      continue;
    }
    if (ch === '"') {
      let j = i + 1;
      let val = '';
      while (j < src.length && src[j] !== '"') {
        if (src[j] === '\\' && j + 1 < src.length) {
          val += src[j + 1];
          j += 2;
        } else {
          val += src[j];
          j += 1;
        }
      }
      if (j >= src.length) return null;
      tokens.push({ type: 'string', value: val });
      i = j + 1;
      continue;
    }
    if (/[A-Za-z0-9_-]/.test(ch)) {
      let j = i;
      while (j < src.length && /[A-Za-z0-9_-]/.test(src[j])) j += 1;
      tokens.push({ type: 'ident', value: src.slice(i, j) });
      i = j;
      continue;
    }
    return null;
  }
  return tokens;
}

function evalCfgTokens(tokens, profile) {
  let pos = 0;
  const peek = () => tokens[pos] ?? null;

  function parseExpr() {
    const tok = peek();
    if (!tok || tok.type !== 'ident') return 'unknown';
    pos += 1;
    const name = tok.value;

    if (peek()?.type === '(') {
      pos += 1;
      const args = [];
      while (peek() && peek().type !== ')') {
        args.push(parseExpr());
        if (peek()?.type === ',') pos += 1;
        else break;
      }
      if (peek()?.type === ')') pos += 1;
      else return 'unknown';

      if (name === 'all') {
        if (args.includes(false)) return false;
        if (args.includes('unknown')) return 'unknown';
        return true;
      }
      if (name === 'any') {
        if (args.includes(true)) return true;
        if (args.includes('unknown')) return 'unknown';
        return false;
      }
      if (name === 'not') {
        if (args.length !== 1) return 'unknown';
        if (args[0] === true) return false;
        if (args[0] === false) return true;
        return 'unknown';
      }
      return 'unknown';
    }

    if (peek()?.type === '=') {
      pos += 1;
      const valTok = peek();
      if (!valTok || valTok.type !== 'string') return 'unknown';
      pos += 1;
      if (!KNOWN_KV_KEYS.has(name)) return 'unknown';
      return profile[name] === valTok.value;
    }

    if (name === 'unix') return Boolean(profile.unix);
    if (name === 'windows') return Boolean(profile.windows);
    if (name === 'wasm') return profile.target_family === 'wasm';
    return 'unknown';
  }

  const result = parseExpr();
  if (pos !== tokens.length) return 'unknown';
  return result;
}

export function matchesCargoTargetSpec(targetSpec, targetProfile) {
  const trimmed = String(targetSpec ?? '').trim();
  if (!trimmed) return false;
  if (!trimmed.startsWith('cfg(')) {
    return trimmed === targetProfile.triple;
  }
  if (!trimmed.endsWith(')')) return true;
  const inner = trimmed.slice(4, -1).trim();
  const tokens = tokenizeCfg(inner);
  if (!tokens || tokens.length === 0) return true;
  return evalCfgTokens(tokens, targetProfile) !== false;
}

function normalizeDepSpec(spec) {
  if (spec && typeof spec === 'object') return { ...spec };
  return { version: String(spec ?? '') };
}

function resolveDepSpec(depKey, spec, workspaceDeps, { repoRoot, crateDir } = {}) {
  const member = normalizeDepSpec(spec);
  if (member.workspace === true && workspaceDeps && Object.prototype.hasOwnProperty.call(workspaceDeps, depKey)) {
    const ws = normalizeDepSpec(workspaceDeps[depKey]);
    const features = [...new Set([
      ...(Array.isArray(ws.features) ? ws.features : []),
      ...(Array.isArray(member.features) ? member.features : []),
    ])];
    const defaultFeatures = (ws['default-features'] !== false) || (member['default-features'] === true);
    const resolvedPath = typeof ws.path === 'string' && repoRoot
      ? toPosix(path.relative(repoRoot, path.resolve(repoRoot, ws.path)))
      : (typeof ws.path === 'string' ? toPosix(ws.path) : null);
    return {
      ...ws,
      ...member,
      optional: member.optional === true,
      'default-features': defaultFeatures,
      ...(features.length > 0 ? { features } : {}),
      ...(typeof ws.package === 'string' ? { package: ws.package } : {}),
      ...(resolvedPath !== null ? { resolvedPath } : {}),
    };
  }
  const resolvedPath = typeof member.path === 'string' && repoRoot && crateDir
    ? toPosix(path.relative(repoRoot, path.resolve(repoRoot, crateDir, member.path)))
    : null;
  return {
    ...member,
    ...(resolvedPath !== null ? { resolvedPath } : {}),
  };
}

function mergeDepSpecs(prev, next) {
  const a = normalizeDepSpec(prev);
  const b = normalizeDepSpec(next);
  const features = [...new Set([
    ...(Array.isArray(a.features) ? a.features : []),
    ...(Array.isArray(b.features) ? b.features : []),
  ])];
  return {
    ...a,
    ...b,
    optional: a.optional === true && b.optional === true,
    'default-features': (a['default-features'] !== false) || (b['default-features'] !== false),
    ...(features.length > 0 ? { features } : {}),
    ...(a.path && !b.path ? { path: a.path } : {}),
    ...(a.resolvedPath && !b.resolvedPath ? { resolvedPath: a.resolvedPath } : {}),
    ...(a.package && !b.package ? { package: a.package } : {}),
  };
}

export function collectApplicableCargoDepsByKind(toml, targetProfile, ctx = {}) {
  const normalDeps = {};
  const buildDeps = {};
  const addTable = (dest, table) => {
    if (!table || typeof table !== 'object') return;
    for (const [depKey, rawSpec] of Object.entries(table)) {
      const spec = resolveDepSpec(depKey, rawSpec, ctx.workspaceDeps, ctx);
      dest[depKey] = depKey in dest ? mergeDepSpecs(dest[depKey], spec) : spec;
    }
  };
  addTable(normalDeps, toml?.dependencies);
  addTable(buildDeps, toml?.['build-dependencies']);
  if (targetProfile && toml?.target && typeof toml.target === 'object') {
    for (const [targetSpec, targetTable] of Object.entries(toml.target)) {
      if (!targetTable || typeof targetTable !== 'object') continue;
      if (!matchesCargoTargetSpec(targetSpec, targetProfile)) continue;
      addTable(normalDeps, targetTable.dependencies);
      addTable(buildDeps, targetTable['build-dependencies']);
    }
  }
  return { normalDeps, buildDeps };
}

export function collectApplicableCargoDeps(toml, targetProfile, ctx = {}) {
  const { normalDeps, buildDeps } = collectApplicableCargoDepsByKind(toml, targetProfile, ctx);
  const merged = { ...normalDeps };
  for (const [depKey, spec] of Object.entries(buildDeps)) {
    merged[depKey] = depKey in merged ? mergeDepSpecs(merged[depKey], spec) : spec;
  }
  return merged;
}
