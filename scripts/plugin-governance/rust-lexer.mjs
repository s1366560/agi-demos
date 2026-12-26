// Zero-dependency fail-closed Rust lexer, delimiter matcher, path reader,
// and Kleene 3-valued cfg(...) expression evaluator for wasm32 reachability.
import { WASM32_TARGET_PROFILE } from './cargo-cfg.mjs';

const KNOWN_KV_KEYS = new Set([
  'target_arch',
  'target_os',
  'target_family',
  'target_env',
  'target_vendor',
  'target_pointer_width',
]);

function isIdentStart(ch) {
  return /[A-Za-z_]/.test(ch);
}

function isIdentContinue(ch) {
  return /[A-Za-z0-9_]/.test(ch);
}

function decodeRustString(src, startIdx) {
  let i = startIdx + 1;
  let value = '';
  while (i < src.length) {
    const ch = src[i];
    if (ch === '"') return { value, nextIdx: i + 1 };
    if (ch === '\\') {
      if (i + 1 >= src.length) return null;
      const esc = src[i + 1];
      if (esc === '\n' || (esc === '\r' && src[i + 2] === '\n')) {
        i += esc === '\r' ? 3 : 2;
        while (i < src.length && (src[i] === ' ' || src[i] === '\t' || src[i] === '\n' || src[i] === '\r')) i += 1;
        continue;
      }
      if (esc === 'n') { value += '\n'; i += 2; continue; }
      if (esc === 'r') { value += '\r'; i += 2; continue; }
      if (esc === 't') { value += '\t'; i += 2; continue; }
      if (esc === '0') { value += '\0'; i += 2; continue; }
      if (esc === '\\' || esc === '"' || esc === "'") { value += esc; i += 2; continue; }
      if (esc === 'x') {
        const hex = src.slice(i + 2, i + 4);
        if (!/^[0-9A-Fa-f]{2}$/.test(hex)) return null;
        value += String.fromCharCode(Number.parseInt(hex, 16));
        i += 4;
        continue;
      }
      if (esc === 'u' && src[i + 2] === '{') {
        const endBrace = src.indexOf('}', i + 3);
        if (endBrace < 0) return null;
        const hex = src.slice(i + 3, endBrace).replace(/_/g, '');
        if (!/^[0-9A-Fa-f]{1,6}$/.test(hex)) return null;
        const cp = Number.parseInt(hex, 16);
        if (cp > 0x10ffff) return null;
        value += String.fromCodePoint(cp);
        i = endBrace + 1;
        continue;
      }
      return null;
    }
    value += ch;
    i += 1;
  }
  return null;
}

function decodeRustRawString(src, quoteStartIdx, hashes) {
  const closer = `"${'#'.repeat(hashes)}`;
  const closeIdx = src.indexOf(closer, quoteStartIdx + 1);
  if (closeIdx < 0) return null;
  return {
    value: src.slice(quoteStartIdx + 1, closeIdx),
    nextIdx: closeIdx + closer.length,
  };
}

export function tokenizeRust(source) {
  const tokens = [];
  const len = source.length;
  let i = 0;

  while (i < len) {
    const ch = source[i];
    if (ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r' || ch === '\f' || ch === '\v' || ch === '\ufeff') {
      i += 1;
      continue;
    }
    if (ch === '/' && source[i + 1] === '/') {
      i += 2;
      while (i < len && source[i] !== '\n') i += 1;
      continue;
    }
    if (ch === '/' && source[i + 1] === '*') {
      let depth = 1;
      i += 2;
      while (i < len && depth > 0) {
        if (source[i] === '/' && source[i + 1] === '*') {
          depth += 1;
          i += 2;
        } else if (source[i] === '*' && source[i + 1] === '/') {
          depth -= 1;
          i += 2;
        } else {
          i += 1;
        }
      }
      if (depth !== 0) return null;
      continue;
    }

    // Raw byte / raw C strings: br"...", br#"..."#, cr"...", cr#"..."#
    if ((ch === 'b' || ch === 'c') && source[i + 1] === 'r' && (source[i + 2] === '"' || source[i + 2] === '#')) {
      let j = i + 2;
      let hashes = 0;
      while (j < len && source[j] === '#') { hashes += 1; j += 1; }
      if (source[j] === '"') {
        const res = decodeRustRawString(source, j, hashes);
        if (!res) return null;
        tokens.push({ type: 'other_string', value: res.value });
        i = res.nextIdx;
        continue;
      }
    }

    // Byte / C strings: b"...", c"..."
    if ((ch === 'b' || ch === 'c') && source[i + 1] === '"') {
      const res = decodeRustString(source, i + 1);
      if (!res) return null;
      tokens.push({ type: 'other_string', value: res.value });
      i = res.nextIdx;
      continue;
    }

    // Byte char literal: b'a', b'\''
    if (ch === 'b' && source[i + 1] === "'") {
      let j = i + 2;
      if (j >= len) return null;
      if (source[j] === '\\') {
        j += 1;
        if (j >= len) return null;
        j += source[j] === 'x' ? 3 : 1;
      } else {
        if (source[j] === "'" || source[j] === '\n' || source[j] === '\r') return null;
        j += 1;
      }
      if (source[j] !== "'") return null;
      tokens.push({ type: 'char', value: source.slice(i, j + 1) });
      i = j + 1;
      continue;
    }

    // Raw string r"..." / r#"..."# vs raw identifier r#ident
    if (ch === 'r' && (source[i + 1] === '"' || source[i + 1] === '#')) {
      let j = i + 1;
      let hashes = 0;
      while (j < len && source[j] === '#') { hashes += 1; j += 1; }
      if (source[j] === '"') {
        const res = decodeRustRawString(source, j, hashes);
        if (!res) return null;
        tokens.push({ type: 'string', value: res.value });
        i = res.nextIdx;
        continue;
      }
      if (hashes === 1 && j < len && isIdentStart(source[j])) {
        let k = j + 1;
        while (k < len && isIdentContinue(source[k])) k += 1;
        tokens.push({ type: 'raw_ident', value: source.slice(j, k) });
        i = k;
        continue;
      }
    }

    if (ch === '"') {
      const res = decodeRustString(source, i);
      if (!res) return null;
      tokens.push({ type: 'string', value: res.value });
      i = res.nextIdx;
      continue;
    }

    // Char literal vs lifetime
    if (ch === "'") {
      if (i + 1 >= len) return null;
      if (source[i + 1] === '\\') {
        let j = i + 2;
        if (j >= len) return null;
        if (source[j] === 'x') j += 3;
        else if (source[j] === 'u' && source[j + 1] === '{') {
          const endBrace = source.indexOf('}', j + 2);
          if (endBrace < 0) return null;
          j = endBrace + 1;
        } else {
          j += 1;
        }
        if (source[j] !== "'") return null;
        tokens.push({ type: 'char', value: source.slice(i, j + 1) });
        i = j + 1;
        continue;
      }
      const cp = source.codePointAt(i + 1);
      const step = cp !== undefined && cp > 0xffff ? 2 : 1;
      if (source[i + 1] !== "'" && source[i + 1] !== '\n' && source[i + 1] !== '\r' && source[i + 1 + step] === "'") {
        tokens.push({ type: 'char', value: source.slice(i, i + 2 + step) });
        i += 2 + step;
        continue;
      }
      if (source.startsWith("'r#", i) && i + 3 < len && isIdentStart(source[i + 3])) {
        let j = i + 4;
        while (j < len && isIdentContinue(source[j])) j += 1;
        tokens.push({ type: 'lifetime', value: source.slice(i, j) });
        i = j;
        continue;
      }
      if (isIdentStart(source[i + 1])) {
        let j = i + 2;
        while (j < len && isIdentContinue(source[j])) j += 1;
        tokens.push({ type: 'lifetime', value: source.slice(i, j) });
        i = j;
        continue;
      }
      return null;
    }

    if (isIdentStart(ch)) {
      let j = i + 1;
      while (j < len && isIdentContinue(source[j])) j += 1;
      tokens.push({ type: 'ident', value: source.slice(i, j) });
      i = j;
      continue;
    }

    if (/[0-9]/.test(ch)) {
      let j = i + 1;
      while (j < len && /[0-9A-Za-z_]/.test(source[j])) j += 1;
      tokens.push({ type: 'number', value: source.slice(i, j) });
      i = j;
      continue;
    }

    if (ch === ':' && source[i + 1] === ':') {
      tokens.push({ type: 'punct', value: '::' });
      i += 2;
      continue;
    }
    if (ch === '-' && source[i + 1] === '>') {
      tokens.push({ type: 'punct', value: '->' });
      i += 2;
      continue;
    }
    if (ch === '=' && source[i + 1] === '>') {
      tokens.push({ type: 'punct', value: '=>' });
      i += 2;
      continue;
    }
    if ('()[]{};,.!#=:+-*/%&|^<>?@$~'.includes(ch)) {
      tokens.push({ type: 'punct', value: ch });
      i += 1;
      continue;
    }
    return null;
  }

  const matchClose = new Map();
  const stack = [];
  const pairs = { '(': ')', '[': ']', '{': '}' };
  for (let idx = 0; idx < tokens.length; idx += 1) {
    const t = tokens[idx];
    if (t.type !== 'punct') continue;
    if (t.value === '(' || t.value === '[' || t.value === '{') {
      stack.push({ idx, expect: pairs[t.value] });
    } else if (t.value === ')' || t.value === ']' || t.value === '}') {
      if (stack.length === 0 || stack[stack.length - 1].expect !== t.value) return null;
      matchClose.set(stack.pop().idx, idx);
    }
  }
  if (stack.length !== 0) return null;
  return { tokens, matchClose };
}

export function evalCfgSlice(tokens, startIdx, endIdx, matchClose, opts) {
  const { profile, activeFeatures, test } = opts;
  let pos = startIdx;
  const peek = () => (pos < endIdx ? tokens[pos] : null);

  function parseExpr() {
    const tok = peek();
    if (!tok || tok.type !== 'ident') return { ok: false, reason: 'cfg_expected_ident' };
    pos += 1;
    const name = tok.value;

    if (peek()?.type === 'punct' && peek().value === '(') {
      const openIdx = pos;
      const closeIdx = matchClose.get(openIdx);
      if (closeIdx === undefined || closeIdx >= endIdx) return { ok: false, reason: 'cfg_unclosed_group' };
      pos = openIdx + 1;
      const args = [];
      while (pos < closeIdx) {
        const sub = parseExpr();
        if (!sub.ok) return sub;
        args.push(sub.value);
        if (pos < closeIdx) {
          if (tokens[pos].type === 'punct' && tokens[pos].value === ',') {
            pos += 1;
          } else {
            return { ok: false, reason: 'cfg_expected_comma' };
          }
        }
      }
      pos = closeIdx + 1;

      if (name === 'all') {
        if (args.includes(false)) return { ok: true, value: false };
        if (args.includes('unknown')) return { ok: true, value: 'unknown' };
        return { ok: true, value: true };
      }
      if (name === 'any') {
        if (args.includes(true)) return { ok: true, value: true };
        if (args.includes('unknown')) return { ok: true, value: 'unknown' };
        return { ok: true, value: false };
      }
      if (name === 'not') {
        if (args.length !== 1) return { ok: false, reason: 'cfg_not_arity' };
        if (args[0] === true) return { ok: true, value: false };
        if (args[0] === false) return { ok: true, value: true };
        return { ok: true, value: 'unknown' };
      }
      return { ok: false, reason: `cfg_unknown_combinator:${name}` };
    }

    if (peek()?.type === 'punct' && peek().value === '=') {
      pos += 1;
      const valTok = peek();
      if (!valTok || valTok.type !== 'string') return { ok: false, reason: 'cfg_expected_string_value' };
      pos += 1;
      if (name === 'feature') return { ok: true, value: activeFeatures.has(valTok.value) };
      if (KNOWN_KV_KEYS.has(name)) return { ok: true, value: profile[name] === valTok.value };
      return { ok: true, value: 'unknown' };
    }

    if (name === 'true') return { ok: true, value: true };
    if (name === 'false') return { ok: true, value: false };
    if (name === 'test') return { ok: true, value: Boolean(test) };
    if (name === 'doctest') return { ok: true, value: false };
    if (name === 'unix') return { ok: true, value: Boolean(profile.unix) };
    if (name === 'windows') return { ok: true, value: Boolean(profile.windows) };
    return { ok: true, value: 'unknown' };
  }

  if (startIdx >= endIdx) return { ok: false, reason: 'cfg_empty' };
  const result = parseExpr();
  if (!result.ok) return result;
  if (pos !== endIdx) return { ok: false, reason: 'cfg_trailing_tokens' };
  return result;
}

export function evalRustCfgExpr(cfgSource, options = {}) {
  const lexed = tokenizeRust(String(cfgSource ?? ''));
  if (!lexed) return { ok: false, reason: 'cfg_lex_error' };
  return evalCfgSlice(lexed.tokens, 0, lexed.tokens.length, lexed.matchClose, {
    profile: options.profile ?? WASM32_TARGET_PROFILE,
    activeFeatures: options.activeFeatures ?? new Set(),
    test: options.test ?? false,
  });
}

export function readPath(tokens, startIdx, endIdx) {
  let i = startIdx;
  const parts = [];
  if (i < endIdx && tokens[i].type === 'punct' && tokens[i].value === '::') i += 1;
  if (i >= endIdx || (tokens[i].type !== 'ident' && tokens[i].type !== 'raw_ident')) return null;
  parts.push(tokens[i].value);
  i += 1;
  while (i + 1 < endIdx && tokens[i].type === 'punct' && tokens[i].value === '::') {
    const next = tokens[i + 1];
    if (next.type !== 'ident' && next.type !== 'raw_ident') return null;
    parts.push(next.value);
    i += 2;
  }
  return { name: parts.join('::'), nextIdx: i };
}

export function splitTopLevelCommas(tokens, startIdx, endIdx, matchClose) {
  const spans = [];
  let segStart = startIdx;
  let i = startIdx;
  while (i < endIdx) {
    const t = tokens[i];
    if (t.type === 'punct' && (t.value === '(' || t.value === '[' || t.value === '{')) {
      i = matchClose.get(i) + 1;
      continue;
    }
    if (t.type === 'punct' && t.value === ',') {
      spans.push([segStart, i]);
      segStart = i + 1;
    }
    i += 1;
  }
  if (segStart < endIdx) spans.push([segStart, endIdx]);
  return spans;
}

export function skipBalancedUntil(tokens, startIdx, endIdx, matchClose, { stopOnBrace = true, stopOnSemi = true } = {}) {
  let i = startIdx;
  while (i < endIdx) {
    const t = tokens[i];
    if (t.type === 'punct') {
      if (t.value === '(' || t.value === '[') {
        i = matchClose.get(i) + 1;
        continue;
      }
      if (t.value === '{') {
        const closeIdx = matchClose.get(i);
        if (stopOnBrace) return { ok: true, endIdx: closeIdx + 1, braceOpen: i, braceClose: closeIdx };
        i = closeIdx + 1;
        continue;
      }
      if (t.value === ';' && stopOnSemi) {
        return { ok: true, endIdx: i + 1, braceOpen: -1, braceClose: -1 };
      }
    }
    i += 1;
  }
  return { ok: false, reason: 'unterminated_item' };
}

export function parseItemHeader(tokens, i, endIdx, matchClose) {
  let pos = i;
  if (pos < endIdx && tokens[pos].type === 'ident' && tokens[pos].value === 'pub') {
    pos += 1;
    if (pos < endIdx && tokens[pos].value === '(') pos = matchClose.get(pos) + 1;
  }
  let sawModifier = false;
  if (pos < endIdx && tokens[pos].type === 'ident' && tokens[pos].value === 'default') { pos += 1; sawModifier = true; }
  if (pos < endIdx && tokens[pos].type === 'ident' && tokens[pos].value === 'const') {
    const next = tokens[pos + 1];
    if (next?.type === 'ident' && (next.value === 'fn' || next.value === 'unsafe' || next.value === 'extern')) {
      pos += 1;
      sawModifier = true;
    }
  }
  if (pos < endIdx && tokens[pos].type === 'ident' && tokens[pos].value === 'async') { pos += 1; sawModifier = true; }
  if (pos < endIdx && tokens[pos].type === 'ident' && tokens[pos].value === 'unsafe') { pos += 1; sawModifier = true; }
  if (pos < endIdx && tokens[pos].type === 'ident' && tokens[pos].value === 'extern') {
    if (tokens[pos + 1]?.type === 'ident' && tokens[pos + 1].value === 'crate') return { kind: 'extern_crate', kwIdx: pos };
    pos += 1;
    sawModifier = true;
    if (pos < endIdx && tokens[pos].type === 'string') pos += 1;
    if (pos < endIdx && tokens[pos].value === '{') return { kind: 'extern_block', kwIdx: pos };
  }
  if (pos >= endIdx) return null;
  const kw = tokens[pos];
  if (kw.type === 'ident') {
    if (kw.value === 'mod' && !sawModifier) return { kind: 'mod', kwIdx: pos };
    if (kw.value === 'macro_rules' && !sawModifier && pos + 1 < endIdx && tokens[pos + 1].value === '!') {
      return { kind: 'macro_rules', kwIdx: pos };
    }
    if (kw.value === 'use') return { kind: 'use_item', kwIdx: pos };
    if (kw.value === 'const' || kw.value === 'static' || kw.value === 'type') return { kind: 'semi_item', kwIdx: pos };
    if (['fn', 'struct', 'enum', 'union', 'trait', 'impl'].includes(kw.value)) return { kind: 'brace_or_semi', kwIdx: pos };
  }
  const mp = readPath(tokens, i, endIdx);
  if (mp && mp.nextIdx + 1 < endIdx && tokens[mp.nextIdx].value === '!') {
    const d = tokens[mp.nextIdx + 1];
    if (d.type === 'punct' && (d.value === '(' || d.value === '[' || d.value === '{')) {
      return { kind: 'item_macro', macroName: mp.name, delimIdx: mp.nextIdx + 1 };
    }
  }
  return null;
}

export function extractUseBindings(tokens, useKwIdx, itemEnd, matchClose) {
  if (useKwIdx + 1 >= itemEnd || tokens[itemEnd - 1]?.type !== 'punct' || tokens[itemEnd - 1]?.value !== ';') {
    return { ok: false, reason: 'malformed_use_terminator' };
  }
  const bindings = [];

  function parseTree(startIdx, endIdx, prefix, leadingColonColon, depth) {
    if (depth > 16) return { ok: false, reason: 'use_tree_max_depth' };
    if (startIdx >= endIdx) return { ok: false, reason: 'empty_use_tree' };
    let pos = startIdx;
    let lead = leadingColonColon;
    if (prefix.length === 0 && tokens[pos].type === 'punct' && tokens[pos].value === '::') {
      lead = true;
      pos += 1;
      if (pos >= endIdx) return { ok: false, reason: 'dangling_use_colons' };
    }
    if (tokens[pos].type === 'punct' && tokens[pos].value === '*') {
      if (pos + 1 !== endIdx) return { ok: false, reason: 'trailing_after_use_glob' };
      bindings.push({ wildcard: true, leadingColonColon: lead, segments: [...prefix], boundName: null, isAlias: false });
      return { ok: true };
    }
    if (tokens[pos].type === 'punct' && tokens[pos].value === '{') {
      const closeIdx = matchClose.get(pos);
      if (closeIdx === undefined || closeIdx + 1 !== endIdx) return { ok: false, reason: 'malformed_use_group' };
      const parts = splitTopLevelCommas(tokens, pos + 1, closeIdx, matchClose);
      for (const [s, e] of parts) {
        if (s >= e) continue;
        const sub = parseTree(s, e, prefix, lead, depth + 1);
        if (!sub.ok) return sub;
      }
      return { ok: true };
    }

    const segs = [...prefix];
    while (pos < endIdx) {
      const tok = tokens[pos];
      if (tok.type !== 'ident' && tok.type !== 'raw_ident') return { ok: false, reason: 'expected_use_ident' };
      segs.push(tok.value);
      pos += 1;
      if (pos < endIdx && tokens[pos].type === 'punct' && tokens[pos].value === '::') {
        pos += 1;
        if (pos >= endIdx) return { ok: false, reason: 'dangling_use_colons' };
        if (tokens[pos].type === 'punct' && (tokens[pos].value === '{' || tokens[pos].value === '*')) {
          return parseTree(pos, endIdx, segs, lead, depth + 1);
        }
        continue;
      }
      break;
    }

    const isSelfLeaf = segs.length > 1 && segs[segs.length - 1] === 'self';
    const effectiveSegs = isSelfLeaf ? segs.slice(0, -1) : segs;
    const defaultBound = effectiveSegs[effectiveSegs.length - 1] ?? null;

    if (pos < endIdx) {
      if (tokens[pos].type === 'ident' && tokens[pos].value === 'as' && pos + 2 === endIdx) {
        const aliasTok = tokens[pos + 1];
        if (aliasTok.type !== 'ident' && aliasTok.type !== 'raw_ident') return { ok: false, reason: 'expected_use_alias' };
        const boundName = aliasTok.value === '_' ? null : aliasTok.value;
        bindings.push({ wildcard: false, leadingColonColon: lead, segments: effectiveSegs, boundName, isAlias: true });
        return { ok: true };
      }
      return { ok: false, reason: 'trailing_use_tokens' };
    }
    bindings.push({ wildcard: false, leadingColonColon: lead, segments: effectiveSegs, boundName: defaultBound, isAlias: false });
    return { ok: true };
  }

  const res = parseTree(useKwIdx + 1, itemEnd - 1, [], false, 0);
  return res.ok ? { ok: true, bindings } : res;
}
