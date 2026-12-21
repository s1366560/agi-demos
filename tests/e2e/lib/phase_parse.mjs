// Shared JS/TS/Rust source-parsing, comment-stripping, and file-scanning
// helpers for opaque-box E2E contract audits. Zero external dependencies.
import fs from 'node:fs';
import path from 'node:path';
import { findMatchingDelimiter, stripRustCfgTestItems } from './source_parsers.mjs';
import { stripJsComments, walkFiles } from './static_audit.mjs';

const CLOSE_DELIM = { '(': ')', '[': ']', '{': '}' };
const ARROW_STMT_RE = /^(?:(?:export|declare|async)\s+)?(?:const|let|var|function|class|interface|type|import|if|else|for|while|switch|try|return|throw|break|continue)\b(?!\s*=)/;

export function readFileOrEmpty(filePath) {
  return fs.existsSync(filePath) ? fs.readFileSync(filePath, 'utf8') : '';
}

export function stripRustComments(src) {
  const len = src.length;
  const out = [];
  let i = 0;
  while (i < len) {
    const ch = src[i];
    const next = i + 1 < len ? src[i + 1] : '';
    if (ch === '/' && next === '/') {
      out.push(' ', ' '); i += 2;
      while (i < len && src[i] !== '\n') { out.push(' '); i += 1; }
      continue;
    }
    if (ch === '/' && next === '*') {
      out.push(' ', ' '); i += 2;
      let depth = 1;
      while (i < len && depth > 0) {
        if (src[i] === '/' && src[i + 1] === '*') { depth += 1; out.push(' ', ' '); i += 2; }
        else if (src[i] === '*' && src[i + 1] === '/') { depth -= 1; out.push(' ', ' '); i += 2; }
        else { out.push(src[i] === '\n' ? '\n' : ' '); i += 1; }
      }
      continue;
    }
    if ((ch === 'r' || ((ch === 'b' || ch === 'c') && next === 'r')) && (i === 0 || !/[A-Za-z0-9_]/.test(src[i - 1]))) {
      let j = ch === 'r' ? i + 1 : i + 2;
      let hashes = 0;
      while (j < len && src[j] === '#') { hashes += 1; j += 1; }
      if (j < len && src[j] === '"') {
        const closer = `"${'#'.repeat(hashes)}`;
        const closeIdx = src.indexOf(closer, j + 1);
        const end = closeIdx >= 0 ? closeIdx + closer.length : len;
        out.push(src.slice(i, end)); i = end; continue;
      }
    }
    if (ch === '"' || ((ch === 'b' || ch === 'c') && next === '"' && (i === 0 || !/[A-Za-z0-9_]/.test(src[i - 1])))) {
      let j = ch === '"' ? i + 1 : i + 2;
      while (j < len) {
        if (src[j] === '\\' && j + 1 < len) { j += 2; continue; }
        if (src[j] === '"') { j += 1; break; }
        j += 1;
      }
      out.push(src.slice(i, j)); i = j; continue;
    }
    if (ch === "'") {
      if (i + 2 < len && src[i + 1] === '\\') {
        let j = i + 3;
        while (j < len && src[j] !== "'" && src[j] !== '\n') j += 1;
        if (j < len && src[j] === "'") { out.push(src.slice(i, j + 1)); i = j + 1; continue; }
      } else if (i + 1 < len && src[i + 1] !== "'" && src[i + 1] !== '\n') {
        const cp = src.codePointAt(i + 1);
        const cpLen = cp !== undefined && cp > 0xffff ? 2 : 1;
        if (i + 1 + cpLen < len && src[i + 1 + cpLen] === "'") {
          out.push(src.slice(i, i + 2 + cpLen)); i += 2 + cpLen; continue;
        }
      }
    }
    out.push(ch); i += 1;
  }
  return out.join('');
}

export function skipQuotedString(src, startIdx) {
  const q = src[startIdx];
  let i = startIdx + 1;
  while (i < src.length) {
    if (src[i] === '\\' && i + 1 < src.length) { i += 2; continue; }
    if (q === '`' && src[i] === '$' && src[i + 1] === '{') {
      const close = findMatchingDelimiter(src, i + 1, '{', '}');
      i = close >= 0 ? close + 1 : src.length; continue;
    }
    if (src[i] === q) return i + 1;
    i += 1;
  }
  return src.length;
}

function buildAnglePairs(inner, mode) {
  const isType = mode === true || mode === 'type';
  const pairs = new Map();
  const stack = [];
  let inDefault = false;
  for (let j = 0; j < inner.length; j += 1) {
    const c = inner[j];
    if (c === "'" || c === '"' || c === '`') { j = skipQuotedString(inner, j) - 1; continue; }
    if (CLOSE_DELIM[c]) { const cl = findMatchingDelimiter(inner, j, c, CLOSE_DELIM[c]); if (cl < 0) break; j = cl; continue; }
    if (c === '=' && inner[j + 1] === '>') { j += 1; continue; }
    if (c === ';' || (c === '&' && inner[j + 1] === '&') || (c === '|' && inner[j + 1] === '|') || (c === '?' && inner[j + 1] === '?')) {
      stack.length = 0; if (c !== ';') j += 1; continue;
    }
    if (c === '=' && stack.length === 0 && inner[j + 1] !== '=' && !'!=<>'.includes(inner[j - 1] ?? '')) { inDefault = true; continue; }
    if (c === ',' && stack.length === 0) { inDefault = false; continue; }
    if (c === '<' && inner[j + 1] !== '=' && inner[j + 1] !== '<' && inner[j - 1] !== '<') {
      const afterIdent = /[A-Za-z0-9_$]/.test(inner[j - 1] ?? '');
      const afterAs = /\b(?:as|satisfies)\s+[A-Za-z_$][A-Za-z0-9_$.]*\s*$/.test(inner.slice(Math.max(0, j - 64), j));
      const canOpen = isType
        ? (afterIdent && (!inDefault || !/\s/.test(inner[j + 1] ?? '') || afterAs)) || afterAs || (!inDefault && /(?:^|[:(|&,])\s*$/.test(inner.slice(Math.max(0, j - 16), j)))
        : (afterIdent && (!/\s/.test(inner[j + 1] ?? '') || afterAs)) || afterAs;
      if (canOpen) stack.push(j);
    } else if (c === '>' && stack.length > 0) {
      pairs.set(stack.pop(), j);
    }
  }
  return pairs;
}

export function splitTopLevelArgs(inner, trackAngles = false) {
  const anglePairs = trackAngles && inner.includes('<') ? buildAnglePairs(inner, trackAngles) : null;
  const args = [];
  let start = 0, i = 0;
  const len = inner.length;
  while (i < len) {
    const ch = inner[i];
    if (ch === "'" || ch === '"' || ch === '`') { i = skipQuotedString(inner, i); continue; }
    if (CLOSE_DELIM[ch]) { const cl = findMatchingDelimiter(inner, i, ch, CLOSE_DELIM[ch]); i = cl >= 0 ? cl + 1 : len; continue; }
    if (anglePairs && ch === '<' && anglePairs.has(i)) { i = anglePairs.get(i) + 1; continue; }
    if (ch === ',') { args.push(inner.slice(start, i).trim()); start = i + 1; }
    i += 1;
  }
  const tail = inner.slice(start).trim();
  if (tail.length > 0) args.push(tail);
  return args;
}

function extractArrowRhs(src, startIdx) {
  if (startIdx >= src.length) return null;
  if (src[startIdx] === '{') { const cb = findMatchingDelimiter(src, startIdx, '{', '}'); return cb > startIdx ? src.slice(startIdx + 1, cb) : null; }
  let i = startIdx;
  while (i < src.length) {
    const c = src[i];
    if (c === "'" || c === '"' || c === '`') { i = skipQuotedString(src, i); continue; }
    if (CLOSE_DELIM[c]) { const cl = findMatchingDelimiter(src, i, c, CLOSE_DELIM[c]); i = cl >= 0 ? cl + 1 : src.length; continue; }
    if (c === '\n') { let n = i + 1; while (n < src.length && /[ \t\r]/.test(src[n])) n += 1; if (ARROW_STMT_RE.test(src.slice(n, n + 40))) break; }
    if (',);}]'.includes(c)) break;
    i += 1;
  }
  return src.slice(startIdx, i).trim() || null;
}

function isFnTypeParamList(inner) {
  const t = inner.trim();
  if (!t) return true;
  return splitTopLevelArgs(t, 'type').every((p) => {
    const q = p.startsWith('...') ? p.slice(3).trimStart() : p;
    if (/^[A-Za-z_$][A-Za-z0-9_$]*\??\s*:/.test(q)) return true;
    if (q[0] !== '{' && q[0] !== '[') return false;
    const cl = findMatchingDelimiter(q, 0, q[0], CLOSE_DELIM[q[0]]);
    return cl > 0 && /^\??\s*:/.test(q.slice(cl + 1).trimStart());
  });
}

export function extractCallableBody(src, openParenIdx, blockOnly = false) {
  const closeParen = findMatchingDelimiter(src, openParenIdx, '(', ')');
  if (closeParen <= openParenIdx) return null;
  let i = closeParen + 1;
  const len = src.length;
  const skipWs = () => { while (i < len && /\s/.test(src[i])) i += 1; };
  skipWs();
  if (i < len && src[i] === ':') {
    i += 1;
    let angle = 0, prevParen = null;
    while (i < len) {
      const c = src[i];
      if (/\s/.test(c)) { i += 1; continue; }
      if (c === "'" || c === '"' || c === '`') { prevParen = null; i = skipQuotedString(src, i); continue; }
      if (c === '{' && angle === 0) {
        prevParen = null;
        const after = findMatchingDelimiter(src, i, '{', '}');
        if (after < 0) return null;
        let look = after + 1; while (look < len && /\s/.test(src[look])) look += 1;
        if (src.slice(look, look + 2) === '=>' || (src[look] && '|&[{?:'.includes(src[look]))) { i = after + 1; continue; }
        break;
      }
      if (c === '=' && src[i + 1] === '>') {
        if (angle === 0 && !blockOnly && (prevParen === null || !isFnTypeParamList(prevParen))) break;
        prevParen = null; i += 2; continue;
      }
      if (CLOSE_DELIM[c]) {
        const cl = findMatchingDelimiter(src, i, c, CLOSE_DELIM[c]);
        if (cl < 0) return null;
        prevParen = c === '(' && angle === 0 ? src.slice(i + 1, cl) : null;
        i = cl + 1; continue;
      }
      prevParen = null;
      if (c === '<') angle += 1;
      else if (c === '>' && angle > 0) angle -= 1;
      else if (c === ';' && angle === 0) return null;
      i += 1;
    }
  }
  skipWs();
  if (!blockOnly && src.slice(i, i + 2) === '=>') { i += 2; skipWs(); return extractArrowRhs(src, i); }
  return i < len && src[i] === '{' ? extractArrowRhs(src, i) : null;
}

function scanTsTypeEnd(src, startIdx, stopAtAssign) {
  let i = startIdx, angle = stopAtAssign ? 0 : 1;
  while (i < src.length) {
    const c = src[i];
    if (c === "'" || c === '"' || c === '`') { i = skipQuotedString(src, i); continue; }
    if (CLOSE_DELIM[c]) { const cl = findMatchingDelimiter(src, i, c, CLOSE_DELIM[c]); if (cl < 0) return -1; i = cl + 1; continue; }
    if (c === '=' && src[i + 1] === '>') { i += 2; continue; }
    if (c === '<') angle += 1;
    else if (c === '>') { if (angle > 0) angle -= 1; if (!stopAtAssign && angle === 0) return i + 1; }
    else if (stopAtAssign && angle === 0) { if (c === '=' && src[i + 1] !== '=') return i; if (';,})]'.includes(c)) return -1; }
    i += 1;
  }
  return -1;
}

function extractCallableFromInit(src, startIdx) {
  let i = startIdx;
  const skipWs = () => { while (i < src.length && /\s/.test(src[i])) i += 1; };
  skipWs();
  for (let d = 0; d < 4; d += 1) {
    const w = /^(?:React\.)?(?:useCallback|memo|forwardRef)\b/.exec(src.slice(i));
    if (!w) break;
    i += w[0].length; skipWs();
    if (src[i] === '<') { i = scanTsTypeEnd(src, i + 1, false); if (i < 0) return null; skipWs(); }
    if (src[i] !== '(') return null;
    i += 1; skipWs();
  }
  const kw = /^(?:async\b\s*)?(?:function\b(?:\s+[A-Za-z_$][A-Za-z0-9_$]*)?\s*)?/.exec(src.slice(i));
  if (kw) { i += kw[0].length; skipWs(); }
  if (src[i] === '<') { i = scanTsTypeEnd(src, i + 1, false); if (i < 0) return null; skipWs(); }
  if (src[i] === '(') {
    const cp = findMatchingDelimiter(src, i, '(', ')'), body = extractCallableBody(src, i, /\bfunction\b/.test(kw?.[0] ?? ''));
    return body !== null ? { body, paramsRaw: cp > i ? src.slice(i + 1, cp) : '' } : null;
  }
  const sp = /^([A-Za-z_$][A-Za-z0-9_$]*)\s*=>\s*/.exec(src.slice(i));
  const body = sp ? extractArrowRhs(src, i + sp[0].length) : null;
  return body !== null ? { body, paramsRaw: sp[1] } : null;
}

export function extractNamedCallable(src, name) {
  const esc = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const skipWs = (idx) => { while (idx < src.length && /\s/.test(src[idx])) idx += 1; return idx; };
  const specs = [
    [new RegExp(`\\bfunction\\s+${esc}\\b`, 'g'), false],
    [new RegExp(`\\b(?:const|let|var)\\s+${esc}\\b`, 'g'), true],
    [new RegExp(`(?:^|[\\n;{}])[ \\t\\r]*(?:(?:public|private|protected|static|readonly|async)[ \\t\\r]+)*${esc}\\b`, 'g'), null],
  ];
  for (const [re, isAssign] of specs) {
    let m;
    while ((m = re.exec(src)) !== null) {
      let i = skipWs(m.index + m[0].length);
      if (isAssign !== false && src[i] === ':') { i = scanTsTypeEnd(src, i + 1, true); if (i < 0) continue; }
      if (isAssign !== false && src[i] === '=' && src[i + 1] !== '=' && src[i + 1] !== '>') {
        const res = extractCallableFromInit(src, i + 1);
        if (res !== null) return res;
        continue;
      }
      if (isAssign === true) continue;
      if (src[i] === '<') { i = scanTsTypeEnd(src, i + 1, false); if (i < 0) continue; i = skipWs(i); }
      if (src[i] === '(') {
        const cp = findMatchingDelimiter(src, i, '(', ')'), body = extractCallableBody(src, i, true);
        if (body !== null) return { body, paramsRaw: cp > i ? src.slice(i + 1, cp) : '' };
      }
    }
  }
  return null;
}

export function extractNamedFunctionBody(src, name) { return extractNamedCallable(src, name)?.body ?? null; }

export function extractClassBody(src, className) {
  const esc = className.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const m = new RegExp(`\\bclass\\s+${esc}\\b[^{]*\\{`).exec(src);
  if (!m) return null;
  const ob = m.index + m[0].length - 1;
  const cb = findMatchingDelimiter(src, ob, '{', '}');
  return cb > ob ? src.slice(ob + 1, cb) : null;
}

function readFilesWith(files, stripFn) {
  const byFile = {}, chunks = [];
  for (const file of files) {
    const raw = fs.readFileSync(file, 'utf8'), stripped = stripFn(raw);
    byFile[file] = { raw, stripped };
    chunks.push(stripped);
  }
  return { files, byFile, combined: chunks.join('\n') };
}

export function readDirStripped(dirPath, predicate = (p) => /\.(ts|tsx|js|mjs)$/.test(p)) {
  const files = walkFiles(dirPath, (p) => predicate(p) && !/\.(test|spec)\.(ts|tsx|js|mjs)$/.test(p));
  return readFilesWith(files, stripJsComments);
}

export function readRustNonTestDir(dirPath) {
  const files = walkFiles(dirPath, (p) => {
    const norm = path.relative(dirPath, p).replace(/\\/g, '/');
    return norm.endsWith('.rs') && !norm.endsWith('_tests.rs') && !norm.endsWith('_test.rs') && !/(?:^|\/)tests(?:\.rs|\/)/.test(norm);
  });
  return readFilesWith(files, (raw) => stripRustComments(stripRustCfgTestItems(raw)));
}

export function readRustNonTestFile(filePath) {
  const raw = readFileOrEmpty(filePath);
  return raw ? stripRustComments(stripRustCfgTestItems(raw)) : '';
}

export function collectCalleeClosure(seedCode, eligibleSrc, maxDepth = 3) {
  const seen = new Set();
  const chunks = [seedCode];
  let frontier = [seedCode];
  for (let depth = 0; depth < maxDepth; depth += 1) {
    const nextFrontier = [];
    for (const chunk of frontier) {
      for (const m of chunk.matchAll(/\b([A-Za-z_$][A-Za-z0-9_$]*)\s*\(/g)) {
        if (seen.has(m[1])) continue;
        seen.add(m[1]);
        const body = extractNamedFunctionBody(eligibleSrc, m[1]);
        if (body) { chunks.push(body); nextFrontier.push(body); }
      }
    }
    if (nextFrontier.length === 0) break;
    frontier = nextFrontier;
  }
  return chunks.join('\n');
}
