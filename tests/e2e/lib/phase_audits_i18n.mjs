// Modular i18n parity audit helpers for Host & all UI plugins (F5.4d).
// Supports binding-first agistackUi.translations resolution, same-file and
// imported spreads, .js->.ts specifiers, camelCase *En/*Zh/*ZhCn names, and
// recursive locale/{en,zh-CN}.json leaf parity. Zero external dependencies.
import fs from 'node:fs';
import path from 'node:path';
import { readDirStripped, splitTopLevelArgs } from './phase_audits.mjs';
import { findMatchingDelimiter } from './source_parsers.mjs';
import { stripJsComments, walkFiles } from './static_audit.mjs';

export function extractObjectBody(src, openBraceIdx) {
  const closeIdx = findMatchingDelimiter(src, openBraceIdx, '{', '}');
  return closeIdx > openBraceIdx ? src.slice(openBraceIdx + 1, closeIdx) : null;
}

export function parseFlatStringObject(body, scope = new Map(), namespaces = new Map()) {
  const entries = new Map();
  if (!body) return entries;
  for (const m of body.matchAll(/\.\.\.([A-Za-z_$][A-Za-z0-9_$]*)(?:\.([A-Za-z_$][A-Za-z0-9_$]*))?/g)) {
    const spreadMap = m[2] ? namespaces.get(m[1])?.get(m[2]) : scope.get(m[1]);
    if (spreadMap) for (const [k, v] of spreadMap.entries()) entries.set(k, v);
  }
  const pairRe =
    /(?:(['"])([^'"\n]+)\1|\b([A-Za-z_$][A-Za-z0-9_$]*))\s*:\s*(?:(['"])((?:\\.|(?!\4)[^\\])*?)\4|`((?:\\.|[^`\\])*)`)/g;
  let m;
  while ((m = pairRe.exec(body)) !== null) {
    const key = m[2] || m[3];
    if (key) entries.set(key, m[5] !== undefined ? m[5] : m[6]);
  }
  return entries;
}

function resolveLocalModulePath(fromFile, spec) {
  const rawBase = path.resolve(path.dirname(fromFile), spec);
  const noExt = rawBase.replace(/\.(?:js|mjs|jsx|ts|tsx)$/i, '');
  const candidates = [
    rawBase, noExt, `${noExt}.ts`, `${noExt}.tsx`, `${noExt}.js`, `${noExt}.mjs`,
    path.join(noExt, 'index.ts'), path.join(noExt, 'index.tsx'),
  ];
  return candidates.find((c) => fs.existsSync(c) && fs.statSync(c).isFile()) || null;
}

export function loadTsModuleDictionaries(filePath, cache = new Map()) {
  const abs = path.resolve(filePath);
  if (cache.has(abs)) return cache.get(abs);
  const empty = { exportsMap: new Map(), scope: new Map(), namespaces: new Map(), stripped: '' };
  if (!fs.existsSync(abs)) return empty;
  cache.set(abs, empty);

  const stripped = stripJsComments(fs.readFileSync(abs, 'utf8'));
  const exportsMap = new Map();
  const scope = new Map();
  const namespaces = new Map();

  for (const im of stripped.matchAll(/\bimport\s+(?!type\b)([^;'"]*?)\bfrom\s+['"](\.[^'"]+)['"]/g)) {
    const clause = im[1].trim();
    const target = resolveLocalModulePath(abs, im[2]);
    if (!target) continue;
    const child = loadTsModuleDictionaries(target, cache);
    const nsMatch = /^\*\s+as\s+([A-Za-z_$][A-Za-z0-9_$]*)$/.exec(clause);
    if (nsMatch) { namespaces.set(nsMatch[1], child.exportsMap); continue; }

    const braceIdx = clause.indexOf('{');
    const defaultPart = (braceIdx === -1 ? clause : clause.slice(0, braceIdx)).replace(/,\s*$/, '').trim();
    if (defaultPart && /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(defaultPart) && child.exportsMap.has('default')) {
      scope.set(defaultPart, child.exportsMap.get('default'));
    }
    if (braceIdx !== -1) {
      const endBrace = clause.indexOf('}', braceIdx);
      if (endBrace > braceIdx) {
        for (const part of clause.slice(braceIdx + 1, endBrace).split(',')) {
          const cleaned = part.trim().replace(/^type\s+/, '');
          if (!cleaned) continue;
          const [orig, alias] = cleaned.split(/\s+as\s+/).map((s) => s.trim());
          if (child.exportsMap.has(orig)) scope.set(alias || orig, child.exportsMap.get(orig));
        }
      }
    }
  }

  for (const rm of stripped.matchAll(/\bexport\s+\{([^}]+)\}\s+from\s+['"](\.[^'"]+)['"]/g)) {
    const target = resolveLocalModulePath(abs, rm[2]);
    if (!target) continue;
    const child = loadTsModuleDictionaries(target, cache);
    for (const part of rm[1].split(',')) {
      const cleaned = part.trim().replace(/^type\s+/, '');
      if (!cleaned) continue;
      const [orig, alias] = cleaned.split(/\s+as\s+/).map((s) => s.trim());
      if (child.exportsMap.has(orig)) {
        exportsMap.set(alias || orig, child.exportsMap.get(orig));
        scope.set(alias || orig, child.exportsMap.get(orig));
      }
    }
  }

  for (const sm of stripped.matchAll(/\bexport\s+\*\s+from\s+['"](\.[^'"]+)['"]/g)) {
    const target = resolveLocalModulePath(abs, sm[1]);
    if (!target) continue;
    const child = loadTsModuleDictionaries(target, cache);
    for (const [k, v] of child.exportsMap.entries()) {
      if (k === 'default') continue;
      exportsMap.set(k, v);
      scope.set(k, v);
    }
  }

  for (const dm of stripped.matchAll(/\b(?:export\s+)?const\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::[^=;]+)?=\s*\{/g)) {
    const body = extractObjectBody(stripped, dm.index + dm[0].length - 1);
    const parsed = parseFlatStringObject(body, scope, namespaces);
    if (parsed.size > 0) {
      scope.set(dm[1], parsed);
      if (dm[0].trimStart().startsWith('export')) exportsMap.set(dm[1], parsed);
    }
  }

  const defObjMatch = /\bexport\s+default\s*\{/.exec(stripped);
  if (defObjMatch) {
    const parsed = parseFlatStringObject(extractObjectBody(stripped, defObjMatch.index + defObjMatch[0].length - 1), scope, namespaces);
    if (parsed.size > 0) exportsMap.set('default', parsed);
  } else {
    const defIdMatch = /\bexport\s+default\s+([A-Za-z_$][A-Za-z0-9_$]*)\b/.exec(stripped);
    if (defIdMatch && scope.has(defIdMatch[1])) exportsMap.set('default', scope.get(defIdMatch[1]));
  }

  for (const m of stripped.matchAll(/\bexport\s+\{([^}]+)\}\s*(?!from\b)/g)) {
    for (const part of m[1].split(',')) {
      const cleaned = part.trim().replace(/^type\s+/, '');
      if (!cleaned) continue;
      const [orig, alias] = cleaned.split(/\s+as\s+/).map((s) => s.trim());
      if (scope.has(orig)) exportsMap.set(alias || orig, scope.get(orig));
    }
  }

  const result = { exportsMap, scope, namespaces, stripped };
  cache.set(abs, result);
  return result;
}

export function loadTsStringDictionaries(filePath) {
  return loadTsModuleDictionaries(filePath).exportsMap;
}

export function diffDictionaryMaps(label, enMap, zhMap) {
  const errors = [];
  if (!enMap || enMap.size === 0) return [`${label}: missing or empty en dictionary`];
  if (!zhMap || zhMap.size === 0) return [`${label}: missing or empty zh-CN dictionary`];
  const missingInZh = [];
  const extraInZh = [];
  const emptyVals = [];
  for (const [k, v] of enMap.entries()) {
    if (!zhMap.has(k)) missingInZh.push(k);
    if (String(v).trim().length === 0) emptyVals.push(`en:${k}`);
  }
  for (const [k, v] of zhMap.entries()) {
    if (!enMap.has(k)) extraInZh.push(k);
    if (String(v).trim().length === 0) emptyVals.push(`zh-CN:${k}`);
  }
  if (missingInZh.length > 0) errors.push(`${label}: zh-CN missing ${missingInZh.length} keys (e.g. ${missingInZh.slice(0, 5).join(', ')})`);
  if (extraInZh.length > 0) errors.push(`${label}: zh-CN has ${extraInZh.length} extra keys (e.g. ${extraInZh.slice(0, 5).join(', ')})`);
  if (emptyVals.length > 0) errors.push(`${label}: empty translation values (${emptyVals.slice(0, 5).join(', ')})`);
  return errors;
}

function resolveTranslationProp(transBody, keyPattern, mod) {
  const propRe = new RegExp(`^${keyPattern}\\s*:\\s*([\\s\\S]*)$`);
  for (const prop of splitTopLevelArgs(transBody, true)) {
    if (keyPattern === '(?:en|[\'"]en[\'"])' && prop === 'en') {
      const map = mod.scope.get('en');
      if (map && map.size > 0) return map;
      continue;
    }
    const pm = propRe.exec(prop);
    if (!pm) continue;
    const val = pm[1].trim();
    if (val.startsWith('{')) {
      const parsed = parseFlatStringObject(extractObjectBody(val, 0), mod.scope, mod.namespaces);
      if (parsed.size > 0) return parsed;
    }
    const nsMatch = /^([A-Za-z_$][A-Za-z0-9_$]*)\.([A-Za-z_$][A-Za-z0-9_$]*)(?:\s+(?:as|satisfies)\b[\s\S]*)?$/.exec(val);
    if (nsMatch) {
      const map = mod.namespaces.get(nsMatch[1])?.get(nsMatch[2]);
      if (map && map.size > 0) return map;
    }
    const idMatch = /^([A-Za-z_$][A-Za-z0-9_$]*)(?:\s+(?:as|satisfies)\b[\s\S]*)?$/.exec(val);
    if (idMatch) {
      const map = mod.scope.get(idMatch[1]);
      if (map && map.size > 0) return map;
    }
  }
  return null;
}

export function findPluginUiDictionaries(pluginDir) {
  const uiSrc = path.join(pluginDir, 'ui/src');
  if (!fs.existsSync(uiSrc)) return { en: null, zh: null };
  const tsFiles = walkFiles(uiSrc, (p) => {
    const rel = path.relative(uiSrc, p).replace(/\\/g, '/');
    return /\.(ts|tsx)$/.test(rel) && !/\.(test|spec)\./.test(rel);
  });
  const cache = new Map();
  let enMap = null;
  let zhMap = null;

  for (const file of tsFiles) {
    const mod = loadTsModuleDictionaries(file, cache);
    for (const tm of mod.stripped.matchAll(/(?:\btranslations\s*:\s*\{|\bconst\s+translations\b\s*(?::[^=;]+)?=\s*\{)/g)) {
      const transBody = extractObjectBody(mod.stripped, tm.index + tm[0].length - 1);
      if (!transBody) continue;
      const resolvedEn = resolveTranslationProp(transBody, "(?:en|['\"]en['\"])", mod);
      const resolvedZh = resolveTranslationProp(transBody, "['\"]zh-CN['\"]", mod);
      if (resolvedEn && (!enMap || resolvedEn.size > enMap.size)) enMap = resolvedEn;
      if (resolvedZh && (!zhMap || resolvedZh.size > zhMap.size)) zhMap = resolvedZh;
    }
  }
  if (enMap && zhMap) return { en: enMap, zh: zhMap };

  for (const file of tsFiles) {
    const base = path.basename(file).toLowerCase();
    const mod = loadTsModuleDictionaries(file, cache);
    const singleExport = mod.exportsMap.size === 1;
    const isEnFile = base === 'en.ts' || base === 'en.tsx';
    const isZhFile = base === 'zh-cn.ts' || base === 'zh-cn.tsx' || base === 'zhcn.ts';
    for (const [name, map] of mod.exportsMap.entries()) {
      const lower = name.toLowerCase();
      if (lower === 'en' || lower === 'en_dictionary' || lower.endsWith('_en') || /[a-z0-9]En$/.test(name) || (isEnFile && (lower === 'default' || singleExport))) {
        if (!enMap || map.size > enMap.size) enMap = map;
      }
      if (lower === 'zhcn' || lower === 'zh_cn' || lower === 'zh_cn_dictionary' || lower === 'zh' || lower.endsWith('_zhcn') || lower.endsWith('_zh') || /[a-z0-9](?:Zh|ZhCn|ZhCN)$/.test(name) || (isZhFile && (lower === 'default' || singleExport))) {
        if (!zhMap || map.size > zhMap.size) zhMap = map;
      }
    }
  }
  return { en: enMap, zh: zhMap };
}

function flattenJsonLeaves(node, prefix, out, errors, label) {
  if (node === null || node === undefined) { errors.push(`${label}: null/undefined leaf at '${prefix}'`); return; }
  if (typeof node === 'string') { if (prefix) out.set(prefix, node); return; }
  if (typeof node === 'object' && !Array.isArray(node)) {
    for (const [k, v] of Object.entries(node)) flattenJsonLeaves(v, prefix ? `${prefix}.${k}` : k, out, errors, label);
    return;
  }
  errors.push(`${label}: non-string leaf at '${prefix}'`);
}

export function diffJsonLocaleFiles(label, enLocalePath, zhLocalePath, requireBoth) {
  const hasEn = fs.existsSync(enLocalePath);
  const hasZh = fs.existsSync(zhLocalePath);
  if (!hasEn && !hasZh) return requireBoth ? [`${label}: missing locale/en.json and locale/zh-CN.json`] : [];
  if (!hasEn) return [`${label}: missing locale/en.json (locale/zh-CN.json exists)`];
  if (!hasZh) return [`${label}: missing locale/zh-CN.json (locale/en.json exists)`];
  let enObj;
  let zhObj;
  try { enObj = JSON.parse(fs.readFileSync(enLocalePath, 'utf8')); } catch (err) { return [`${label}: invalid JSON in locale/en.json (${err.message})`]; }
  try { zhObj = JSON.parse(fs.readFileSync(zhLocalePath, 'utf8')); } catch (err) { return [`${label}: invalid JSON in locale/zh-CN.json (${err.message})`]; }
  const errors = [];
  const enLeaves = new Map();
  const zhLeaves = new Map();
  flattenJsonLeaves(enObj, '', enLeaves, errors, `${label}/en.json`);
  flattenJsonLeaves(zhObj, '', zhLeaves, errors, `${label}/zh-CN.json`);
  errors.push(...diffDictionaryMaps(label, enLeaves, zhLeaves));
  return errors;
}

export function auditAllPluginI18n(repoRoot) {
  const failures = [];
  const webEnMaps = loadTsStringDictionaries(path.join(repoRoot, 'apps/web/src/i18n/dictionaries/en.ts'));
  const webZhMaps = loadTsStringDictionaries(path.join(repoRoot, 'apps/web/src/i18n/dictionaries/zh-CN.ts'));
  failures.push(...diffDictionaryMaps('apps/web/src/i18n', webEnMaps.get('EN_DICTIONARY'), webZhMaps.get('ZH_CN_DICTIONARY')));

  const pluginsRoot = path.join(repoRoot, 'plugins');
  if (!fs.existsSync(pluginsRoot)) return { ok: false, failures: [...failures, 'F5.4d: plugins/ directory missing'], checkedUiPlugins: [] };

  const uiPlugins = [];
  for (const entry of fs.readdirSync(pluginsRoot, { withFileTypes: true })) {
    if (!entry.isDirectory() || !entry.name.startsWith('agistack.')) continue;
    const pluginDir = path.join(pluginsRoot, entry.name);
    const hasUi = fs.existsSync(path.join(pluginDir, 'ui'));
    const enLocalePath = path.join(pluginDir, 'locale/en.json');
    const zhLocalePath = path.join(pluginDir, 'locale/zh-CN.json');
    if (hasUi) {
      uiPlugins.push(entry.name);
      const { en, zh } = findPluginUiDictionaries(pluginDir);
      failures.push(...diffDictionaryMaps(`plugins/${entry.name}/ui`, en, zh));
      failures.push(...diffJsonLocaleFiles(`plugins/${entry.name}/locale`, enLocalePath, zhLocalePath, true));
    } else {
      failures.push(...diffJsonLocaleFiles(`plugins/${entry.name}/locale`, enLocalePath, zhLocalePath, false));
    }
  }
  if (!uiPlugins.includes('agistack.browser')) failures.push('F5.4d: plugins/agistack.browser/ui missing from UI plugin inventory');

  for (const file of [
    path.join(repoRoot, 'apps/web/src/host/RecoveryBanner.tsx'),
    path.join(repoRoot, 'apps/web/src/components/CommandPalette.tsx'),
  ]) {
    if (!fs.existsSync(file)) continue;
    if (/\bzh\s*\?|locale\s*===?\s*['"]zh-CN['"]/.test(stripJsComments(fs.readFileSync(file, 'utf8')))) {
      failures.push(`F5.4d: inline bilingual ternary remains in ${path.relative(repoRoot, file)}`);
    }
  }
  for (const pid of uiPlugins) {
    const uiSrcDir = path.join(pluginsRoot, pid, 'ui/src');
    if (!fs.existsSync(uiSrcDir)) continue;
    for (const [file, { stripped }] of Object.entries(readDirStripped(uiSrcDir).byFile)) {
      if (/\buseCopy\s*\(|\bzh\s*\?\s*['"`]|locale\s*===?\s*['"]zh-CN['"]/.test(stripped)) {
        failures.push(`F5.4d: inline bilingual hack remains in ${path.relative(repoRoot, file)}`);
      }
    }
  }
  return { ok: failures.length === 0, failures, checkedUiPlugins: uiPlugins.sort() };
}
