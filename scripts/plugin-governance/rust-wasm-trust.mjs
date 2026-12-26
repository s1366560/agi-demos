// Trusted namespace/symbol allowlists, Cargo.toml dependency integrity checks,
// exact Rust use-tree validation, and filesystem/git SourceReader helpers for
// fail-closed wasm32 backend reachability analysis.
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import { extractUseBindings } from './rust-lexer.mjs';

const COMMIT_OID_RE = /^[a-f0-9]{40}$/i;

export const RUST_NON_MACRO_KEYWORDS = new Set([
  'as', 'async', 'await', 'break', 'const', 'continue', 'crate', 'dyn', 'else',
  'enum', 'extern', 'false', 'fn', 'for', 'if', 'impl', 'in', 'let', 'loop',
  'match', 'mod', 'move', 'mut', 'pub', 'ref', 'return', 'self', 'Self',
  'static', 'struct', 'super', 'trait', 'true', 'type', 'unsafe', 'use',
  'where', 'while', 'yield',
]);

export const SAFE_ITEM_MACROS = new Set([
  'agistack_plugin_sdk::stream_service',
  'agistack_plugin_sdk::service_adapter',
  'agistack_plugin_sdk::delegate_service',
  'agistack_plugin_sdk::export_guest',
  'agistack_plugin_sdk::export_native',
]);

export const SAFE_STD_EXPR_MACROS = new Set([
  'assert', 'assert_eq', 'assert_ne', 'cfg', 'column', 'compile_error', 'concat',
  'dbg', 'debug_assert', 'debug_assert_eq', 'debug_assert_ne', 'env', 'eprint',
  'eprintln', 'file', 'format', 'format_args', 'line', 'matches', 'module_path',
  'option_env', 'panic', 'print', 'println', 'stringify', 'todo', 'unimplemented',
  'unreachable', 'vec', 'write', 'writeln',
]);

export const SAFE_EXPR_MACROS = new Set([
  ...SAFE_STD_EXPR_MACROS,
  'agistack_plugin_sdk::plugin_manifest',
  'agistack_plugin_sdk_macros::plugin_manifest',
  'json',
  'serde_json::json',
]);

export const TRUSTED_INCLUDE_ASSET_MACROS = new Set([
  'include_str', 'core::include_str', 'std::include_str',
  'include_bytes', 'core::include_bytes', 'std::include_bytes',
]);

export const SAFE_UNSAFE_INNER_ATTRS = new Set([
  'export_name', 'link_name', 'link_section', 'naked', 'no_mangle',
]);

export const SAFE_OUTER_ATTRS = new Set([
  'agistack_plugin', 'agistack_plugin_sdk::agistack_plugin',
  'agistack_plugin_sdk::async_trait', 'agistack_plugin_sdk_macros::agistack_plugin',
  'allow', 'async_trait', 'async_trait::async_trait', 'automatically_derived',
  'bench', 'cfg', 'cfg_attr', 'cold', 'deny', 'deprecated', 'derive', 'doc',
  'expect', 'export_name', 'forbid', 'ignore', 'inline', 'link_name',
  'link_section', 'must_use', 'no_mangle', 'non_exhaustive', 'path', 'repr',
  'serde', 'should_panic', 'test', 'track_caller', 'ts', 'unsafe', 'used', 'warn',
]);

export const SAFE_DERIVES = new Set([
  'Clone', 'Copy', 'Debug', 'Default', 'Deserialize', 'Eq', 'Hash', 'Ord',
  'PartialEq', 'PartialOrd', 'Serialize', 'serde::Deserialize', 'serde::Serialize',
  'std::clone::Clone', 'std::cmp::Eq', 'std::cmp::Ord', 'std::cmp::PartialEq',
  'std::cmp::PartialOrd', 'std::default::Default', 'std::fmt::Debug',
  'std::hash::Hash', 'std::marker::Copy',
]);

const STDLIB_CRATE_NAMESPACES = new Set(['alloc', 'core', 'std']);

export const TRUSTED_CRATE_NAMESPACES = new Set([
  'agistack_plugin_sdk', 'agistack_plugin_sdk_macros', 'alloc', 'async_trait',
  'core', 'serde', 'serde_json', 'std',
]);

export const PROTECTED_BARE_SYMBOLS = new Set([
  ...TRUSTED_CRATE_NAMESPACES,
  'agistack_plugin', 'async_trait', 'delegate_service', 'export_guest',
  'export_native', 'include', 'include_bytes', 'include_str', 'json',
  'plugin_manifest', 'service_adapter', 'stream_service',
  'Clone', 'Copy', 'Debug', 'Default', 'Deserialize', 'Eq', 'Hash', 'Ord',
  'PartialEq', 'PartialOrd', 'Serialize',
  ...SAFE_STD_EXPR_MACROS,
]);

export const PROTECTED_ALIAS_TARGETS = PROTECTED_BARE_SYMBOLS;

export function isSafeExprMacroName(macroName) {
  if (SAFE_EXPR_MACROS.has(macroName)) return true;
  const stdPrefix = /^(?:std|core|alloc)::([A-Za-z_][A-Za-z0-9_]*)$/.exec(macroName);
  return Boolean(stdPrefix && SAFE_STD_EXPR_MACROS.has(stdPrefix[1]));
}

function checkDepSpec(depKey, spec, baseDir, rootWorkspaceDeps) {
  const crateIdent = depKey.replace(/-/g, '_');
  if (!TRUSTED_CRATE_NAMESPACES.has(crateIdent)) return { ok: true };
  if (STDLIB_CRATE_NAMESPACES.has(crateIdent)) {
    return { ok: false, reason: `shadowed_stdlib_dep:${depKey}` };
  }
  if (!spec || typeof spec !== 'object') return { ok: true };
  if (spec.workspace === true) {
    if (!rootWorkspaceDeps || typeof rootWorkspaceDeps !== 'object' || !(depKey in rootWorkspaceDeps)) {
      return { ok: false, reason: `unresolved_workspace_trusted_dep:${depKey}` };
    }
    const wsCheck = checkDepSpec(depKey, rootWorkspaceDeps[depKey], '', null);
    if (!wsCheck.ok) return wsCheck;
  }
  if (typeof spec.package === 'string' && spec.package.replace(/-/g, '_') !== crateIdent) {
    return { ok: false, reason: `renamed_trusted_dep:${depKey}` };
  }
  if (typeof spec.git === 'string' || typeof spec.registry === 'string') {
    return { ok: false, reason: `untrusted_dep_source:${depKey}` };
  }
  if (typeof spec.path === 'string') {
    const resolvedPath = baseDir
      ? path.posix.normalize(path.posix.join(baseDir, spec.path))
      : path.posix.normalize(spec.path);
    if (crateIdent === 'agistack_plugin_sdk' && resolvedPath !== 'crates/plugin-sdk') {
      return { ok: false, reason: `untrusted_sdk_path:${spec.path}` };
    }
    if (crateIdent === 'agistack_plugin_sdk_macros' && resolvedPath !== 'crates/plugin-sdk-macros') {
      return { ok: false, reason: `untrusted_sdk_macros_path:${spec.path}` };
    }
    if (crateIdent !== 'agistack_plugin_sdk' && crateIdent !== 'agistack_plugin_sdk_macros') {
      return { ok: false, reason: `untrusted_dep_path:${depKey}` };
    }
  }
  return { ok: true };
}

export function validateTrustedCargoDeps(cargoToml, backendDir, rootCargoToml = null) {
  const rootWorkspaceDeps = rootCargoToml?.workspace?.dependencies ?? null;
  const tables = [cargoToml.dependencies];
  if (cargoToml.target && typeof cargoToml.target === 'object') {
    for (const targetTable of Object.values(cargoToml.target)) {
      if (targetTable && typeof targetTable === 'object') tables.push(targetTable.dependencies);
    }
  }
  for (const deps of tables) {
    if (!deps || typeof deps !== 'object') continue;
    for (const [depKey, spec] of Object.entries(deps)) {
      const check = checkDepSpec(depKey, spec, backendDir, rootWorkspaceDeps);
      if (!check.ok) return check;
    }
  }
  return { ok: true };
}

export function validateActiveUseItem(tokens, kwIdx, itemEnd, matchClose, activeLocalModNames) {
  const parsed = extractUseBindings(tokens, kwIdx, itemEnd, matchClose);
  if (!parsed.ok) return parsed;
  for (const b of parsed.bindings) {
    const root = b.segments[0] ?? null;
    if (b.wildcard) {
      const allowedLocalWildcard = !b.leadingColonColon
        && b.segments.length === 1
        && (root === 'super' || activeLocalModNames.has(root));
      if (!allowedLocalWildcard) {
        return { ok: false, reason: `disallowed_wildcard_use:${b.segments.join('::')}` };
      }
      continue;
    }
    if (b.boundName === null) continue;
    if (b.isAlias && PROTECTED_ALIAS_TARGETS.has(b.boundName)) {
      return { ok: false, reason: `shadowed_allowlisted_symbol:${b.boundName}` };
    }
    if (PROTECTED_BARE_SYMBOLS.has(b.boundName)) {
      const fromTrustedCrate = root !== null && TRUSTED_CRATE_NAMESPACES.has(root) && b.segments.length >= 2;
      if (!fromTrustedCrate) {
        return { ok: false, reason: `untrusted_symbol_import:${b.segments.join('::')}` };
      }
    }
  }
  return { ok: true };
}

export function createFsSourceReader(repoRoot) {
  const root = path.resolve(repoRoot);
  return {
    exists(relPosix) {
      const abs = path.join(root, relPosix);
      if (!existsSync(abs)) return false;
      try { return statSync(abs).isFile(); } catch { return false; }
    },
    readText(relPosix) {
      const abs = path.join(root, relPosix);
      if (!existsSync(abs)) return null;
      try { return readFileSync(abs, 'utf8'); } catch { return null; }
    },
  };
}

export function createGitTreeSourceReader(repoRoot, commitOid, prefixDirPosix) {
  if (!commitOid || !COMMIT_OID_RE.test(commitOid)) return null;
  let treeOut;
  try {
    treeOut = execFileSync('git', ['-c', 'core.quotepath=false', 'ls-tree', '-r', '--name-only', commitOid, '--', prefixDirPosix], {
      cwd: repoRoot,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    });
  } catch {
    return null;
  }
  const files = new Set(treeOut.split(/\r?\n/).map((line) => line.trim()).filter(Boolean));
  const textCache = new Map();
  const readGitBlob = (relPosix) => {
    if (textCache.has(relPosix)) return textCache.get(relPosix);
    try {
      const text = execFileSync('git', ['show', `${commitOid}:${relPosix}`], {
        cwd: repoRoot,
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'ignore'],
      });
      textCache.set(relPosix, text);
      return text;
    } catch {
      textCache.set(relPosix, null);
      return null;
    }
  };
  return {
    exists(relPosix) {
      return files.has(relPosix);
    },
    readText(relPosix) {
      if (relPosix !== 'Cargo.toml' && !files.has(relPosix)) return null;
      return readGitBlob(relPosix);
    },
  };
}

export function isProvenUnreachableWasmBackendRsFile({
  relFile,
  headReachability,
  baseReachability,
  headExists,
  baseExists,
}) {
  if (typeof relFile !== 'string' || !relFile.endsWith('.rs')) return false;
  if (!headReachability?.complete || !baseReachability?.complete) return false;
  if (!headExists && !baseExists) return false;
  if (headExists && !headReachability.excludedRsFiles.has(relFile)) return false;
  if (baseExists && !baseReachability.excludedRsFiles.has(relFile)) return false;
  return true;
}
