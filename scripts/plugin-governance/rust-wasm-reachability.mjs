// Zero-dependency, strictly fail-closed Rust wasm32 (--no-default-features --lib)
// module reachability analyzer for first-party wasm_module plugin backends.
//
// Proves which backend/**/*.rs files belong strictly to #[cfg(...)] === false
// module subtrees under wasm32-unknown-unknown with zero crate features and
// test = false, while keeping every reachable file, non-.rs asset, orphan file,
// and ambiguous/unsupported Rust construct conservatively included (fail closed).
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import { WASM32_TARGET_PROFILE } from './cargo-cfg.mjs';
import {
  collectDeclaredLocalModNames,
  evalCfgSlice,
  evalRustCfgExpr,
  parseItemHeader,
  readPath,
  skipBalancedUntil,
  splitTopLevelCommas,
  tokenizeRust,
} from './rust-lexer.mjs';
import { parseToml } from './toml.mjs';

export { evalRustCfgExpr };

const COMMIT_OID_RE = /^[a-f0-9]{40}$/i;
const MAX_FILES = 512;
const MAX_DEPTH = 32;

const RUST_NON_MACRO_KEYWORDS = new Set([
  'as', 'async', 'await', 'break', 'const', 'continue', 'crate', 'dyn', 'else',
  'enum', 'extern', 'false', 'fn', 'for', 'if', 'impl', 'in', 'let', 'loop',
  'match', 'mod', 'move', 'mut', 'pub', 'ref', 'return', 'self', 'Self',
  'static', 'struct', 'super', 'trait', 'true', 'type', 'unsafe', 'use',
  'where', 'while', 'yield',
]);

const SAFE_ITEM_MACROS = new Set([
  'agistack_plugin_sdk::stream_service',
  'agistack_plugin_sdk::service_adapter',
  'agistack_plugin_sdk::delegate_service',
  'agistack_plugin_sdk::export_guest',
  'agistack_plugin_sdk::export_native',
]);

const SAFE_STD_EXPR_MACROS = new Set([
  'assert', 'assert_eq', 'assert_ne', 'cfg', 'column', 'compile_error', 'concat',
  'dbg', 'debug_assert', 'debug_assert_eq', 'debug_assert_ne', 'env', 'eprint',
  'eprintln', 'file', 'format', 'format_args', 'line', 'matches', 'module_path',
  'option_env', 'panic', 'print', 'println', 'stringify', 'todo', 'unimplemented',
  'unreachable', 'vec', 'write', 'writeln',
]);

const SAFE_EXPR_MACROS = new Set([
  ...SAFE_STD_EXPR_MACROS,
  'agistack_plugin_sdk::plugin_manifest',
  'agistack_plugin_sdk_macros::plugin_manifest',
  'json',
  'serde_json::json',
]);

const TRUSTED_INCLUDE_ASSET_MACROS = new Set([
  'include_str', 'core::include_str', 'std::include_str',
  'include_bytes', 'core::include_bytes', 'std::include_bytes',
]);

const SAFE_UNSAFE_INNER_ATTRS = new Set([
  'export_name', 'link_name', 'link_section', 'naked', 'no_mangle',
]);

const SAFE_OUTER_ATTRS = new Set([
  'agistack_plugin', 'agistack_plugin_sdk::agistack_plugin',
  'agistack_plugin_sdk::async_trait', 'agistack_plugin_sdk_macros::agistack_plugin',
  'allow', 'async_trait', 'async_trait::async_trait', 'automatically_derived',
  'bench', 'cfg', 'cfg_attr', 'cold', 'deny', 'deprecated', 'derive', 'doc',
  'expect', 'export_name', 'forbid', 'ignore', 'inline', 'link_name',
  'link_section', 'must_use', 'no_mangle', 'non_exhaustive', 'path', 'repr',
  'serde', 'should_panic', 'test', 'track_caller', 'ts', 'unsafe', 'used', 'warn',
]);

const SAFE_DERIVES = new Set([
  'Clone', 'Copy', 'Debug', 'Default', 'Deserialize', 'Eq', 'Hash', 'Ord',
  'PartialEq', 'PartialOrd', 'Serialize', 'serde::Deserialize', 'serde::Serialize',
  'std::clone::Clone', 'std::cmp::Eq', 'std::cmp::Ord', 'std::cmp::PartialEq',
  'std::cmp::PartialOrd', 'std::default::Default', 'std::fmt::Debug',
  'std::hash::Hash', 'std::marker::Copy',
]);

const PROTECTED_BARE_SYMBOLS = new Set([
  'agistack_plugin', 'async_trait', 'delegate_service', 'export_guest',
  'export_native', 'include', 'include_bytes', 'include_str', 'json',
  'plugin_manifest', 'service_adapter', 'stream_service',
  'Clone', 'Copy', 'Debug', 'Default', 'Deserialize', 'Eq', 'Hash', 'Ord',
  'PartialEq', 'PartialOrd', 'Serialize',
  ...SAFE_STD_EXPR_MACROS,
]);

const PROTECTED_ALIAS_TARGETS = new Set([
  ...PROTECTED_BARE_SYMBOLS,
  'agistack_plugin_sdk', 'agistack_plugin_sdk_macros', 'alloc', 'core',
  'serde', 'serde_json', 'std',
]);

const TRUSTED_USE_ROOTS = new Set([
  'agistack_plugin_sdk', 'agistack_plugin_sdk_macros', 'alloc', 'async_trait',
  'core', 'crate', 'self', 'serde', 'serde_json', 'std', 'super',
]);

function toPosix(p) {
  return p.split(path.sep).join('/');
}

function normalizePosixWithin(baseDirPosix, relTarget) {
  if (typeof relTarget !== 'string' || !relTarget.trim()) return null;
  if (relTarget.includes('\\') || relTarget.includes('\0') || relTarget.startsWith('/') || /^[A-Za-z]:/.test(relTarget)) {
    return null;
  }
  return path.posix.normalize(path.posix.join(baseDirPosix, relTarget));
}

function isStrictlyInside(parentPosix, candidatePosix) {
  if (!candidatePosix || candidatePosix === '..' || candidatePosix.startsWith('../')) return false;
  return candidatePosix === parentPosix || candidatePosix.startsWith(`${parentPosix}/`);
}

function isSafeExprMacroName(macroName) {
  if (SAFE_EXPR_MACROS.has(macroName)) return true;
  const stdPrefix = /^(?:std|core|alloc)::([A-Za-z_][A-Za-z0-9_]*)$/.exec(macroName);
  return Boolean(stdPrefix && SAFE_STD_EXPR_MACROS.has(stdPrefix[1]));
}

function validateDeriveAttr(tokens, openParenIdx, closeParenIdx, matchClose) {
  const args = splitTopLevelCommas(tokens, openParenIdx + 1, closeParenIdx, matchClose);
  if (args.length === 0) return false;
  for (const [s, e] of args) {
    const p = readPath(tokens, s, e);
    if (!p || p.nextIdx !== e || !SAFE_DERIVES.has(p.name)) return false;
  }
  return true;
}

function validateActiveUseItem(tokens, kwIdx, itemEnd, localModNames) {
  let rootIdx = kwIdx + 1;
  if (rootIdx < itemEnd && tokens[rootIdx].type === 'punct' && tokens[rootIdx].value === '::') rootIdx += 1;
  const rootTok = tokens[rootIdx];
  if (!rootTok || (rootTok.type !== 'ident' && rootTok.type !== 'raw_ident')) {
    return { ok: false, reason: 'grouped_or_malformed_root_use' };
  }
  const rootName = rootTok.value;
  if (TRUSTED_USE_ROOTS.has(rootName) || localModNames.has(rootName)) return { ok: true };

  for (let i = rootIdx; i < itemEnd; i += 1) {
    const t = tokens[i];
    if (t.type === 'punct' && t.value === '*') {
      return { ok: false, reason: `external_wildcard_use:${rootName}` };
    }
    if ((t.type === 'ident' || t.type === 'raw_ident') && PROTECTED_BARE_SYMBOLS.has(t.value)) {
      const next = tokens[i + 1];
      const isLeaf = !next || next.type !== 'punct' || next.value !== '::';
      if (isLeaf) return { ok: false, reason: `untrusted_symbol_import:${rootName}::${t.value}` };
    }
  }
  return { ok: true };
}

function scanTokensForIncludesAndMacros(tokens, startIdx, endIdx, matchClose, state, currentFile, cfgOpts, localModNames = new Set()) {
  for (let i = startIdx; i < endIdx; i += 1) {
    const t = tokens[i];
    if (t.type === 'punct' && t.value === '#') {
      if (i + 2 < endIdx && tokens[i + 1].type === 'punct' && tokens[i + 1].value === '!'
        && tokens[i + 2].type === 'punct' && tokens[i + 2].value === '[') {
        const closeBracket = matchClose.get(i + 2);
        const res = validateOuterOrInnerAttr(tokens, i + 3, closeBracket, matchClose, cfgOpts, state, currentFile, { isInner: true });
        if (!res.ok) return res;
        i = closeBracket;
        continue;
      }
      if (i + 1 < endIdx && tokens[i + 1].type === 'punct' && tokens[i + 1].value === '[') {
        const closeBracket = matchClose.get(i + 1);
        const res = validateOuterOrInnerAttr(tokens, i + 2, closeBracket, matchClose, cfgOpts, state, currentFile, { isInner: false });
        if (!res.ok) return res;
        if (res.kind === 'path') return { ok: false, reason: `nested_path_attr:${currentFile}` };
        i = closeBracket;
        continue;
      }
    }
    if (t.type === 'ident' && t.value === 'mod') {
      return { ok: false, reason: `mod_inside_block:${currentFile}` };
    }
    if (t.type === 'ident' && t.value === 'macro_rules' && i + 1 < endIdx && tokens[i + 1].type === 'punct' && tokens[i + 1].value === '!') {
      return { ok: false, reason: `active_macro_rules:${currentFile}` };
    }
    if (t.type === 'ident' && t.value === 'use') {
      const sk = skipBalancedUntil(tokens, i, endIdx, matchClose, { stopOnBrace: false, stopOnSemi: true });
      if (!sk.ok) return { ok: false, reason: `unterminated_local_use:${currentFile}` };
      const useCheck = validateActiveUseItem(tokens, i, sk.endIdx, localModNames);
      if (!useCheck.ok) return useCheck;
    }
    if (t.type === 'ident' && t.value === 'as' && i + 1 < endIdx) {
      const target = tokens[i + 1];
      if ((target.type === 'ident' || target.type === 'raw_ident') && PROTECTED_ALIAS_TARGETS.has(target.value)) {
        return { ok: false, reason: `shadowed_allowlisted_symbol:${target.value}` };
      }
    }
    if (t.type === 'ident' || t.type === 'raw_ident' || (t.type === 'punct' && t.value === '::')) {
      const p = readPath(tokens, i, endIdx);
      if (p && p.nextIdx + 1 < endIdx && tokens[p.nextIdx].type === 'punct' && tokens[p.nextIdx].value === '!') {
        const delim = tokens[p.nextIdx + 1];
        if (delim.type === 'punct' && (delim.value === '(' || delim.value === '[' || delim.value === '{')) {
          const macroName = p.name;
          if (t.type === 'ident' && !macroName.includes('::') && RUST_NON_MACRO_KEYWORDS.has(macroName)) continue;
          const closeIdx = matchClose.get(p.nextIdx + 1);
          if (macroName === 'include' || macroName === 'core::include' || macroName === 'std::include') {
            return { ok: false, reason: `include_macro:${currentFile}` };
          }
          if (TRUSTED_INCLUDE_ASSET_MACROS.has(macroName)) {
            const innerStart = p.nextIdx + 2;
            const hasSingleString = (closeIdx === innerStart + 1 && tokens[innerStart].type === 'string')
              || (closeIdx === innerStart + 2 && tokens[innerStart].type === 'string'
                && tokens[innerStart + 1].type === 'punct' && tokens[innerStart + 1].value === ',');
            if (!hasSingleString) return { ok: false, reason: `dynamic_include_asset:${currentFile}` };
            const resolved = normalizePosixWithin(path.posix.dirname(currentFile), tokens[innerStart].value);
            if (!resolved || !isStrictlyInside(state.backendDir, resolved)) {
              return { ok: false, reason: `include_asset_escapes_backend:${tokens[innerStart].value}` };
            }
            if (!state.reader.exists(resolved)) return { ok: false, reason: `missing_include_asset:${resolved}` };
            state.includedAssets.add(resolved);
            if (resolved.endsWith('.rs')) state.reachableRsFiles.add(resolved);
            i = closeIdx;
            continue;
          }
          if (!isSafeExprMacroName(macroName)) return { ok: false, reason: `unknown_macro:${macroName}` };
          const innerCheck = scanTokensForIncludesAndMacros(tokens, p.nextIdx + 2, closeIdx, matchClose, state, currentFile, cfgOpts, localModNames);
          if (!innerCheck.ok) return innerCheck;
          i = closeIdx;
          continue;
        }
      }
    }
  }
  return { ok: true };
}

function validateOuterOrInnerAttr(tokens, innerStart, innerEnd, matchClose, cfgOpts, state, currentFile, { isInner }) {
  const attrPath = readPath(tokens, innerStart, innerEnd);
  if (!attrPath) return { ok: false, reason: `malformed_attr:${currentFile}` };
  const name = attrPath.name;
  const restStart = attrPath.nextIdx;

  if (name === 'cfg') {
    if (
      restStart >= innerEnd || tokens[restStart].type !== 'punct'
      || tokens[restStart].value !== '(' || matchClose.get(restStart) !== innerEnd - 1
    ) {
      return { ok: false, reason: `malformed_cfg_attr_syntax:${currentFile}` };
    }
    const ev = evalCfgSlice(tokens, restStart + 1, innerEnd - 1, matchClose, cfgOpts);
    return ev.ok ? { ok: true, kind: 'cfg', cfgValue: ev.value } : ev;
  }

  if (name === 'path') {
    if (isInner) return { ok: false, reason: `inner_path_attr:${currentFile}` };
    if (
      restStart + 2 !== innerEnd || tokens[restStart].type !== 'punct'
      || tokens[restStart].value !== '=' || tokens[restStart + 1].type !== 'string'
    ) {
      return { ok: false, reason: `malformed_path_attr:${currentFile}` };
    }
    return { ok: true, kind: 'path', pathValue: tokens[restStart + 1].value };
  }

  if (name === 'cfg_attr') {
    if (
      restStart >= innerEnd || tokens[restStart].type !== 'punct'
      || tokens[restStart].value !== '(' || matchClose.get(restStart) !== innerEnd - 1
    ) {
      return { ok: false, reason: `malformed_cfg_attr:${currentFile}` };
    }
    const parts = splitTopLevelCommas(tokens, restStart + 1, innerEnd - 1, matchClose);
    if (parts.length < 2) return { ok: false, reason: `cfg_attr_arity:${currentFile}` };
    const condEval = evalCfgSlice(tokens, parts[0][0], parts[0][1], matchClose, cfgOpts);
    if (!condEval.ok) return condEval;
    for (let k = 1; k < parts.length; k += 1) {
      const [s, e] = parts[k];
      const subPath = readPath(tokens, s, e);
      if (!subPath) return { ok: false, reason: `malformed_cfg_attr_target:${currentFile}` };
      if (subPath.name === 'cfg' || subPath.name === 'cfg_attr' || subPath.name === 'path') {
        return { ok: false, reason: `cfg_attr_controls_cfg_or_path:${subPath.name}` };
      }
      if (condEval.value !== false) {
        const subCheck = validateOuterOrInnerAttr(tokens, s, e, matchClose, cfgOpts, state, currentFile, { isInner });
        if (!subCheck.ok) return subCheck;
      }
    }
    return { ok: true, kind: 'other' };
  }

  if (!SAFE_OUTER_ATTRS.has(name)) return { ok: false, reason: `unknown_attr:${name}` };
  if (name === 'derive') {
    if (
      restStart >= innerEnd || tokens[restStart].type !== 'punct'
      || tokens[restStart].value !== '(' || matchClose.get(restStart) !== innerEnd - 1
      || !validateDeriveAttr(tokens, restStart, innerEnd - 1, matchClose)
    ) {
      return { ok: false, reason: `unknown_derive:${currentFile}` };
    }
  }
  if (name === 'unsafe') {
    if (
      restStart >= innerEnd || tokens[restStart].type !== 'punct'
      || tokens[restStart].value !== '(' || matchClose.get(restStart) !== innerEnd - 1
    ) {
      return { ok: false, reason: `malformed_unsafe_attr:${currentFile}` };
    }
    const innerUnsafe = readPath(tokens, restStart + 1, innerEnd - 1);
    if (!innerUnsafe || !SAFE_UNSAFE_INNER_ATTRS.has(innerUnsafe.name)) {
      return { ok: false, reason: `unknown_unsafe_attr:${innerUnsafe?.name ?? currentFile}` };
    }
  }
  const incCheck = scanTokensForIncludesAndMacros(tokens, restStart, innerEnd, matchClose, state, currentFile, cfgOpts);
  return incCheck.ok ? { ok: true, kind: 'other' } : incCheck;
}

function resolveModuleFileCandidate(reader, backendDir, { currentFile, childSearchDir, insideInlineMod, modName, pathAttr }) {
  if (pathAttr !== null) {
    const baseDir = insideInlineMod ? childSearchDir : path.posix.dirname(currentFile);
    const resolved = normalizePosixWithin(baseDir, pathAttr);
    if (!resolved || !isStrictlyInside(backendDir, resolved)) return { ok: false, reason: `path_escapes_backend:${pathAttr}` };
    if (!reader.exists(resolved)) return { ok: false, reason: `missing_path_module:${resolved}` };
    return { ok: true, file: resolved, isModRs: path.posix.basename(resolved) === 'mod.rs', loadedViaPathAttr: true };
  }
  const fileCand = path.posix.join(childSearchDir, `${modName}.rs`);
  const modRsCand = path.posix.join(childSearchDir, modName, 'mod.rs');
  const hasFile = reader.exists(fileCand);
  const hasModRs = reader.exists(modRsCand);
  if (hasFile && hasModRs) return { ok: false, reason: `ambiguous_module_file:${modName}` };
  if (!hasFile && !hasModRs) return { ok: false, reason: `missing_module_file:${fileCand}` };
  return hasFile
    ? { ok: true, file: fileCand, isModRs: false, loadedViaPathAttr: false }
    : { ok: true, file: modRsCand, isModRs: true, loadedViaPathAttr: false };
}

function collectDisabledModSubtree(state, filePath, isModRs, depth) {
  if (depth > MAX_DEPTH || state.disabledVisited.has(filePath) || !state.reader.exists(filePath)) return;
  state.disabledVisited.add(filePath);
  if (filePath.endsWith('.rs')) state.disabledRsFiles.add(filePath);
  const text = state.reader.readText(filePath);
  if (typeof text !== 'string') return;
  const lexed = tokenizeRust(text);
  if (!lexed) return;
  const childSearchDir = isModRs
    ? path.posix.dirname(filePath)
    : path.posix.join(path.posix.dirname(filePath), path.posix.basename(filePath, '.rs'));
  scanDisabledModuleBody(state, lexed.tokens, 0, lexed.tokens.length, lexed.matchClose, {
    currentFile: filePath,
    childSearchDir,
    insideInlineMod: false,
    depth,
  });
}

function scanDisabledModuleBody(state, tokens, startIdx, endIdx, matchClose, ctx) {
  if (ctx.depth > MAX_DEPTH) return;
  let i = startIdx;
  while (i < endIdx) {
    if (tokens[i].type === 'punct' && tokens[i].value === ';') { i += 1; continue; }
    if (tokens[i].type === 'punct' && tokens[i].value === '#' && i + 2 < endIdx
      && tokens[i + 1].value === '!' && tokens[i + 2].value === '[') {
      i = matchClose.get(i + 2) + 1;
      continue;
    }
    let pathAttr = null;
    while (i + 1 < endIdx && tokens[i].value === '#' && tokens[i + 1].value === '[') {
      const closeBracket = matchClose.get(i + 1);
      const p = readPath(tokens, i + 2, closeBracket);
      if (p?.name === 'path' && p.nextIdx + 2 === closeBracket
        && tokens[p.nextIdx].value === '=' && tokens[p.nextIdx + 1].type === 'string') {
        pathAttr = tokens[p.nextIdx + 1].value;
      }
      i = closeBracket + 1;
    }
    if (i >= endIdx) break;
    if (tokens[i].type === 'ident' && tokens[i].value === 'pub') {
      i += 1;
      if (i < endIdx && tokens[i].value === '(') i = matchClose.get(i) + 1;
    }
    if (i < endIdx && tokens[i].type === 'ident' && tokens[i].value === 'mod') {
      const nameTok = tokens[i + 1];
      const after = tokens[i + 2];
      if (nameTok && (nameTok.type === 'ident' || nameTok.type === 'raw_ident') && after?.type === 'punct') {
        if (after.value === ';') {
          const resolved = resolveModuleFileCandidate(state.reader, state.backendDir, {
            currentFile: ctx.currentFile,
            childSearchDir: ctx.childSearchDir,
            insideInlineMod: ctx.insideInlineMod,
            modName: nameTok.value,
            pathAttr,
          });
          if (resolved.ok) collectDisabledModSubtree(state, resolved.file, resolved.isModRs, ctx.depth + 1);
          i += 3;
          continue;
        }
        if (after.value === '{') {
          const closeBrace = matchClose.get(i + 2);
          const nextDir = pathAttr !== null
            ? normalizePosixWithin(ctx.insideInlineMod ? ctx.childSearchDir : path.posix.dirname(ctx.currentFile), pathAttr)
            : path.posix.join(ctx.childSearchDir, nameTok.value);
          if (nextDir && isStrictlyInside(state.backendDir, nextDir)) {
            scanDisabledModuleBody(state, tokens, i + 3, closeBrace, matchClose, {
              currentFile: ctx.currentFile,
              childSearchDir: nextDir,
              insideInlineMod: true,
              depth: ctx.depth + 1,
            });
          }
          i = closeBrace + 1;
          continue;
        }
      }
    }
    const next = skipBalancedUntil(tokens, i, endIdx, matchClose, { stopOnBrace: true, stopOnSemi: true });
    if (!next.ok) return;
    i = next.endIdx;
  }
}

function scanActiveModuleBody(state, tokens, startIdx, endIdx, matchClose, cfgOpts, ctx) {
  if (ctx.depth > MAX_DEPTH) return { ok: false, reason: 'max_module_depth_exceeded' };
  const localModNames = collectDeclaredLocalModNames(tokens, startIdx, endIdx, matchClose);
  let i = startIdx;

  while (i < endIdx) {
    if (tokens[i].type === 'punct' && tokens[i].value === ';') { i += 1; continue; }

    if (tokens[i].value === '#' && i + 2 < endIdx && tokens[i + 1].value === '!' && tokens[i + 2].value === '[') {
      const closeBracket = matchClose.get(i + 2);
      const res = validateOuterOrInnerAttr(tokens, i + 3, closeBracket, matchClose, cfgOpts, state, ctx.currentFile, { isInner: true });
      if (!res.ok) return res;
      if (res.kind === 'cfg' && res.cfgValue === false) {
        scanDisabledModuleBody(state, tokens, closeBracket + 1, endIdx, matchClose, ctx);
        return { ok: true };
      }
      i = closeBracket + 1;
      continue;
    }

    let itemDisabled = false;
    let pathAttr = null;
    while (i + 1 < endIdx && tokens[i].value === '#' && tokens[i + 1].value === '[') {
      const closeBracket = matchClose.get(i + 1);
      if (itemDisabled) {
        const p = readPath(tokens, i + 2, closeBracket);
        if (p?.name === 'path' && p.nextIdx + 2 === closeBracket
          && tokens[p.nextIdx].value === '=' && tokens[p.nextIdx + 1].type === 'string') {
          pathAttr = tokens[p.nextIdx + 1].value;
        }
        if (p?.name === 'cfg' || p?.name === 'cfg_attr') {
          const check = validateOuterOrInnerAttr(tokens, i + 2, closeBracket, matchClose, cfgOpts, state, ctx.currentFile, { isInner: false });
          if (!check.ok) return check;
        }
        i = closeBracket + 1;
        continue;
      }
      const res = validateOuterOrInnerAttr(tokens, i + 2, closeBracket, matchClose, cfgOpts, state, ctx.currentFile, { isInner: false });
      if (!res.ok) return res;
      if (res.kind === 'cfg' && res.cfgValue === false) itemDisabled = true;
      if (res.kind === 'path') {
        if (pathAttr !== null) return { ok: false, reason: `duplicate_path_attr:${ctx.currentFile}` };
        pathAttr = res.pathValue;
      }
      i = closeBracket + 1;
    }
    if (i >= endIdx) return { ok: false, reason: `dangling_outer_attr:${ctx.currentFile}` };

    const hdr = parseItemHeader(tokens, i, endIdx, matchClose);
    if (!hdr) return { ok: false, reason: `unsupported_item_syntax:${ctx.currentFile}` };

    if (hdr.kind === 'mod') {
      const nameTok = tokens[hdr.kwIdx + 1];
      const after = tokens[hdr.kwIdx + 2];
      if (!nameTok || (nameTok.type !== 'ident' && nameTok.type !== 'raw_ident') || after?.type !== 'punct') {
        return { ok: false, reason: `malformed_mod_item:${ctx.currentFile}` };
      }
      if (after.value === ';') {
        if (itemDisabled) {
          const resolved = resolveModuleFileCandidate(state.reader, state.backendDir, {
            currentFile: ctx.currentFile,
            childSearchDir: ctx.childSearchDir,
            insideInlineMod: ctx.insideInlineMod,
            modName: nameTok.value,
            pathAttr,
          });
          if (resolved.ok) collectDisabledModSubtree(state, resolved.file, resolved.isModRs, ctx.depth + 1);
          i = hdr.kwIdx + 3;
          continue;
        }
        if (ctx.loadedViaPathAttr && pathAttr === null) return { ok: false, reason: `nested_mod_in_path_attr_file:${ctx.currentFile}` };
        const resolved = resolveModuleFileCandidate(state.reader, state.backendDir, {
          currentFile: ctx.currentFile,
          childSearchDir: ctx.childSearchDir,
          insideInlineMod: ctx.insideInlineMod,
          modName: nameTok.value,
          pathAttr,
        });
        if (!resolved.ok) return resolved;
        const sub = traceActiveFile(state, resolved.file, {
          isModRs: resolved.isModRs,
          loadedViaPathAttr: resolved.loadedViaPathAttr,
          depth: ctx.depth + 1,
        }, cfgOpts);
        if (!sub.ok) return sub;
        i = hdr.kwIdx + 3;
        continue;
      }
      if (after.value === '{') {
        const closeBrace = matchClose.get(hdr.kwIdx + 2);
        const nextDir = pathAttr !== null
          ? normalizePosixWithin(ctx.insideInlineMod ? ctx.childSearchDir : path.posix.dirname(ctx.currentFile), pathAttr)
          : path.posix.join(ctx.childSearchDir, nameTok.value);
        if (itemDisabled) {
          if (nextDir && isStrictlyInside(state.backendDir, nextDir)) {
            scanDisabledModuleBody(state, tokens, hdr.kwIdx + 3, closeBrace, matchClose, {
              currentFile: ctx.currentFile,
              childSearchDir: nextDir,
              insideInlineMod: true,
              depth: ctx.depth + 1,
            });
          }
          i = closeBrace + 1;
          continue;
        }
        if (!nextDir || !isStrictlyInside(state.backendDir, nextDir)) return { ok: false, reason: `inline_mod_path_escapes:${pathAttr}` };
        const sub = scanActiveModuleBody(state, tokens, hdr.kwIdx + 3, closeBrace, matchClose, cfgOpts, {
          currentFile: ctx.currentFile,
          childSearchDir: nextDir,
          insideInlineMod: true,
          loadedViaPathAttr: ctx.loadedViaPathAttr,
          depth: ctx.depth + 1,
        });
        if (!sub.ok) return sub;
        i = closeBrace + 1;
        continue;
      }
      return { ok: false, reason: `malformed_mod_terminator:${ctx.currentFile}` };
    }

    if (pathAttr !== null && !itemDisabled) return { ok: false, reason: `path_attr_on_non_mod:${ctx.currentFile}` };

    if (hdr.kind === 'macro_rules') {
      if (!itemDisabled) return { ok: false, reason: `active_macro_rules:${ctx.currentFile}` };
      const bodyStart = hdr.kwIdx + 3;
      if (bodyStart >= endIdx || !matchClose.has(bodyStart)) return { ok: false, reason: `malformed_macro_rules:${ctx.currentFile}` };
      let nextIdx = matchClose.get(bodyStart) + 1;
      if (tokens[bodyStart].value !== '{') {
        if (nextIdx >= endIdx || tokens[nextIdx].value !== ';') return { ok: false, reason: `malformed_macro_rules:${ctx.currentFile}` };
        nextIdx += 1;
      } else if (nextIdx < endIdx && tokens[nextIdx].value === ';') {
        nextIdx += 1;
      }
      i = nextIdx;
      continue;
    }

    if (hdr.kind === 'item_macro') {
      const closeDelim = matchClose.get(hdr.delimIdx);
      let nextIdx = closeDelim + 1;
      if (tokens[hdr.delimIdx].value !== '{') {
        if (nextIdx >= endIdx || tokens[nextIdx].value !== ';') return { ok: false, reason: `malformed_item_macro:${ctx.currentFile}` };
        nextIdx += 1;
      } else if (nextIdx < endIdx && tokens[nextIdx].value === ';') {
        nextIdx += 1;
      }
      if (!itemDisabled) {
        if (!SAFE_ITEM_MACROS.has(hdr.macroName)) return { ok: false, reason: `unknown_item_macro:${hdr.macroName}` };
        const argCheck = scanTokensForIncludesAndMacros(tokens, hdr.delimIdx + 1, closeDelim, matchClose, state, ctx.currentFile, cfgOpts);
        if (!argCheck.ok) return argCheck;
      }
      i = nextIdx;
      continue;
    }

    let itemEnd;
    if (hdr.kind === 'semi_item' || hdr.kind === 'use_item' || hdr.kind === 'extern_crate') {
      const sk = skipBalancedUntil(tokens, hdr.kwIdx, endIdx, matchClose, { stopOnBrace: false, stopOnSemi: true });
      if (!sk.ok) return sk;
      itemEnd = sk.endIdx;
    } else if (hdr.kind === 'extern_block') {
      itemEnd = matchClose.get(hdr.kwIdx) + 1;
    } else {
      const sk = skipBalancedUntil(tokens, hdr.kwIdx, endIdx, matchClose, { stopOnBrace: true, stopOnSemi: true });
      if (!sk.ok) return sk;
      itemEnd = sk.endIdx;
    }

    if (!itemDisabled) {
      const bodyCheck = scanTokensForIncludesAndMacros(
        tokens,
        i,
        itemEnd,
        matchClose,
        state,
        ctx.currentFile,
        cfgOpts,
        hdr.kind === 'use_item' ? localModNames : new Set(),
      );
      if (!bodyCheck.ok) return bodyCheck;
    }
    i = itemEnd;
  }
  return { ok: true };
}

function traceActiveFile(state, filePath, { isModRs, loadedViaPathAttr, depth }, cfgOpts) {
  if (depth > MAX_DEPTH) return { ok: false, reason: 'max_module_depth_exceeded' };
  if (state.activeVisited.has(filePath)) return { ok: true };
  if (state.activeVisited.size >= MAX_FILES) return { ok: false, reason: 'max_module_files_exceeded' };
  const text = state.reader.readText(filePath);
  if (typeof text !== 'string') return { ok: false, reason: `unreadable_file:${filePath}` };
  const lexed = tokenizeRust(text);
  if (!lexed) return { ok: false, reason: `rust_lex_or_balance_error:${filePath}` };

  state.activeVisited.add(filePath);
  state.reachableRsFiles.add(filePath);

  const childSearchDir = isModRs
    ? path.posix.dirname(filePath)
    : path.posix.join(path.posix.dirname(filePath), path.posix.basename(filePath, '.rs'));
  return scanActiveModuleBody(state, lexed.tokens, 0, lexed.tokens.length, lexed.matchClose, cfgOpts, {
    currentFile: filePath,
    childSearchDir,
    insideInlineMod: false,
    loadedViaPathAttr,
    depth,
  });
}

function createFsSourceReader(repoRoot) {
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
  return {
    exists(relPosix) {
      return files.has(relPosix);
    },
    readText(relPosix) {
      if (!files.has(relPosix)) return null;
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
    },
  };
}

function failClosedResult(reason, crateRoot = null) {
  return {
    complete: false,
    reason,
    crateRoot,
    reachableRsFiles: new Set(),
    disabledRsFiles: new Set(),
    excludedRsFiles: new Set(),
    includedAssets: new Set(),
  };
}

export function resolveWasmModuleBackendReachability(repoRoot, backendRelDir, options = {}) {
  const backendDir = toPosix(backendRelDir).replace(/^\.\//, '').replace(/\/+$/, '');
  const reader = options.reader ?? createFsSourceReader(repoRoot);
  const cargoText = reader.readText(`${backendDir}/Cargo.toml`);
  if (typeof cargoText !== 'string') return failClosedResult('missing_cargo_toml');

  let cargoToml;
  try {
    cargoToml = parseToml(cargoText);
  } catch {
    return failClosedResult('invalid_cargo_toml');
  }
  if (!cargoToml || typeof cargoToml !== 'object') return failClosedResult('invalid_cargo_toml');

  const pkgBuild = cargoToml.package?.build;
  if (typeof pkgBuild === 'string' && pkgBuild.trim()) return failClosedResult('build_script_present');
  if (pkgBuild !== false && reader.exists(`${backendDir}/build.rs`)) return failClosedResult('build_script_present');
  if (cargoToml.lib?.['proc-macro'] === true) return failClosedResult('proc_macro_crate');

  const rawLibPath = typeof cargoToml.lib?.path === 'string' ? cargoToml.lib.path : 'src/lib.rs';
  const crateRoot = normalizePosixWithin(backendDir, rawLibPath);
  if (!crateRoot || !isStrictlyInside(backendDir, crateRoot) || !crateRoot.endsWith('.rs')) {
    return failClosedResult('invalid_lib_path');
  }
  if (!reader.exists(crateRoot)) return failClosedResult('missing_crate_root', crateRoot);

  const state = {
    backendDir,
    reader,
    activeVisited: new Set(),
    disabledVisited: new Set(),
    reachableRsFiles: new Set(),
    disabledRsFiles: new Set(),
    includedAssets: new Set(),
  };
  const cfgOpts = { profile: WASM32_TARGET_PROFILE, activeFeatures: new Set(), test: false };
  const traced = traceActiveFile(state, crateRoot, { isModRs: true, loadedViaPathAttr: false, depth: 0 }, cfgOpts);
  if (!traced.ok) return failClosedResult(traced.reason, crateRoot);

  const excludedRsFiles = new Set();
  for (const file of state.disabledRsFiles) {
    if (!state.reachableRsFiles.has(file)) excludedRsFiles.add(file);
  }
  return {
    complete: true,
    reason: null,
    crateRoot,
    reachableRsFiles: state.reachableRsFiles,
    disabledRsFiles: state.disabledRsFiles,
    excludedRsFiles,
    includedAssets: state.includedAssets,
  };
}

export function resolveWasmModuleBackendReachabilityAtCommit(repoRoot, commitOid, backendRelDir) {
  const backendDir = toPosix(backendRelDir).replace(/^\.\//, '').replace(/\/+$/, '');
  const reader = createGitTreeSourceReader(repoRoot, commitOid, backendDir);
  if (!reader) return { ...failClosedResult('unreadable_git_tree'), reader: null };
  return { ...resolveWasmModuleBackendReachability(repoRoot, backendDir, { reader }), reader };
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
