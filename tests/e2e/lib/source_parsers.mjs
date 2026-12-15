import path from 'node:path';

const REGEX_BEFORE_KEYWORDS = new Set([
  'return', 'throw', 'case', 'in', 'of', 'typeof', 'void',
  'delete', 'new', 'else', 'do', 'yield', 'await', 'instanceof',
]);

const STMT_PAREN_KEYWORDS = new Set(['if', 'while', 'for', 'with']);

const REGEX_BEFORE_CHARS = new Set([
  '(', '[', '{', ',', ';', ':', '=', '!', '?', '&', '|', '^', '~', '+', '-', '*', '%', '<', '>',
]);

function canStartRegexLiteral(src, i, lastToken) {
  const next = i + 1 < src.length ? src[i + 1] : '';
  if (next === '/' || next === '*') return false;
  if (lastToken === '<' && i > 0 && src[i - 1] === '<' && /[A-Za-z_$>]/.test(next)) {
    return false;
  }
  return (
    lastToken === '' ||
    lastToken === '=>' ||
    lastToken === 'stmt_paren' ||
    REGEX_BEFORE_CHARS.has(lastToken) ||
    REGEX_BEFORE_KEYWORDS.has(lastToken)
  );
}

export function escapeRegExp(str) {
  return str.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

export function lineNumberAt(text, index) {
  let line = 1;
  for (let i = 0; i < index && i < text.length; i += 1) {
    if (text[i] === '\n') line += 1;
  }
  return line;
}

export function stripJsComments(src) {
  const len = src.length;
  const out = [];
  let i = 0;
  let lastToken = '';
  const templateBraceDepths = [];
  const parenStack = [];

  while (i < len) {
    const ch = src[i];
    const next = i + 1 < len ? src[i + 1] : '';

    if (ch === '/' && next === '/') {
      out.push(' ', ' ');
      i += 2;
      while (i < len && src[i] !== '\n') {
        out.push(' ');
        i += 1;
      }
      continue;
    }

    if (ch === '/' && next === '*') {
      out.push(' ', ' ');
      i += 2;
      while (i < len) {
        if (src[i] === '*' && i + 1 < len && src[i + 1] === '/') {
          out.push(' ', ' ');
          i += 2;
          break;
        }
        out.push(src[i] === '\n' ? '\n' : ' ');
        i += 1;
      }
      continue;
    }

    if (ch === "'" || ch === '"') {
      const quote = ch;
      out.push(ch);
      i += 1;
      while (i < len) {
        const c = src[i];
        out.push(c);
        i += 1;
        if (c === '\\' && i < len) {
          out.push(src[i]);
          i += 1;
          continue;
        }
        if (c === quote) break;
      }
      lastToken = 'literal';
      continue;
    }

    if (ch === '`') {
      out.push(ch);
      i += 1;
      while (i < len) {
        const c = src[i];
        if (c === '\\' && i + 1 < len) {
          out.push(c, src[i + 1]);
          i += 2;
          continue;
        }
        if (c === '$' && i + 1 < len && src[i + 1] === '{') {
          out.push('$', '{');
          i += 2;
          templateBraceDepths.push(1);
          lastToken = '{';
          break;
        }
        out.push(c);
        i += 1;
        if (c === '`') {
          lastToken = 'literal';
          break;
        }
      }
      continue;
    }

    if (templateBraceDepths.length > 0) {
      if (ch === '{') {
        templateBraceDepths[templateBraceDepths.length - 1] += 1;
        out.push(ch);
        i += 1;
        lastToken = '{';
        continue;
      }
      if (ch === '}') {
        templateBraceDepths[templateBraceDepths.length - 1] -= 1;
        out.push(ch);
        i += 1;
        if (templateBraceDepths[templateBraceDepths.length - 1] === 0) {
          templateBraceDepths.pop();
          while (i < len) {
            const c = src[i];
            if (c === '\\' && i + 1 < len) {
              out.push(c, src[i + 1]);
              i += 2;
              continue;
            }
            if (c === '$' && i + 1 < len && src[i + 1] === '{') {
              out.push('$', '{');
              i += 2;
              templateBraceDepths.push(1);
              lastToken = '{';
              break;
            }
            out.push(c);
            i += 1;
            if (c === '`') {
              lastToken = 'literal';
              break;
            }
          }
        } else {
          lastToken = '}';
        }
        continue;
      }
    }

    if (ch === '/' && canStartRegexLiteral(src, i, lastToken)) {
      out.push(ch);
      i += 1;
      let inCharClass = false;
      while (i < len) {
        const c = src[i];
        out.push(c);
        i += 1;
        if (c === '\\' && i < len) {
          out.push(src[i]);
          i += 1;
          continue;
        }
        if (c === '[') inCharClass = true;
        else if (c === ']') inCharClass = false;
        else if (c === '/' && !inCharClass) break;
        else if (c === '\n') break;
      }
      while (i < len && /[a-z]/i.test(src[i])) {
        out.push(src[i]);
        i += 1;
      }
      lastToken = 'literal';
      continue;
    }

    if (ch === '=' && next === '>') {
      out.push('=', '>');
      i += 2;
      lastToken = '=>';
      continue;
    }

    if ((ch === '+' && next === '+') || (ch === '-' && next === '-')) {
      out.push(ch, next);
      i += 2;
      lastToken = ch + next;
      continue;
    }

    if (/[A-Za-z_$]/.test(ch)) {
      const start = i;
      i += 1;
      while (i < len && /[A-Za-z0-9_$]/.test(src[i])) i += 1;
      const word = src.slice(start, i);
      out.push(word);
      lastToken = lastToken === '.' ? 'prop' : word;
      continue;
    }

    if (/[0-9]/.test(ch)) {
      const start = i;
      i += 1;
      while (i < len && /[0-9A-Za-z_.]/.test(src[i])) i += 1;
      out.push(src.slice(start, i));
      lastToken = 'number';
      continue;
    }

    out.push(ch);
    if (ch === '(') {
      parenStack.push(STMT_PAREN_KEYWORDS.has(lastToken));
      lastToken = '(';
    } else if (ch === ')') {
      const isStmtParen = parenStack.length > 0 ? parenStack.pop() : false;
      lastToken = isStmtParen ? 'stmt_paren' : ')';
    } else if (!/\s/.test(ch)) {
      lastToken = ch;
    }
    i += 1;
  }

  return out.join('');
}

export function findMatchingDelimiter(src, openIdx, openChar, closeChar) {
  let depth = 0;
  let i = openIdx;
  const len = src.length;
  let lastToken = '';
  const templateBraceDepths = [];
  const parenStack = [];

  while (i < len) {
    const ch = src[i];
    const next = i + 1 < len ? src[i + 1] : '';

    if (ch === '/' && next === '/') {
      i += 2;
      while (i < len && src[i] !== '\n') i += 1;
      continue;
    }

    if (ch === '/' && next === '*') {
      i += 2;
      while (i < len) {
        if (src[i] === '*' && i + 1 < len && src[i + 1] === '/') {
          i += 2;
          break;
        }
        i += 1;
      }
      continue;
    }

    if (ch === "'" || ch === '"') {
      const quote = ch;
      i += 1;
      while (i < len) {
        if (src[i] === '\\' && i + 1 < len) {
          i += 2;
          continue;
        }
        if (src[i] === quote) {
          i += 1;
          break;
        }
        i += 1;
      }
      lastToken = 'literal';
      continue;
    }

    if (ch === '`') {
      i += 1;
      while (i < len) {
        const c = src[i];
        if (c === '\\' && i + 1 < len) {
          i += 2;
          continue;
        }
        if (c === '$' && i + 1 < len && src[i + 1] === '{') {
          i += 2;
          templateBraceDepths.push(1);
          lastToken = '{';
          break;
        }
        i += 1;
        if (c === '`') {
          lastToken = 'literal';
          break;
        }
      }
      continue;
    }

    if (templateBraceDepths.length > 0) {
      if (ch === '{') {
        templateBraceDepths[templateBraceDepths.length - 1] += 1;
        if (ch === openChar) depth += 1;
        lastToken = '{';
        i += 1;
        continue;
      }
      if (ch === '}') {
        templateBraceDepths[templateBraceDepths.length - 1] -= 1;
        i += 1;
        if (templateBraceDepths[templateBraceDepths.length - 1] === 0) {
          templateBraceDepths.pop();
          while (i < len) {
            const c = src[i];
            if (c === '\\' && i + 1 < len) {
              i += 2;
              continue;
            }
            if (c === '$' && i + 1 < len && src[i + 1] === '{') {
              i += 2;
              templateBraceDepths.push(1);
              lastToken = '{';
              break;
            }
            i += 1;
            if (c === '`') {
              lastToken = 'literal';
              break;
            }
          }
        } else {
          if (ch === closeChar) {
            depth -= 1;
            if (depth === 0) return i - 1;
          }
          lastToken = '}';
        }
        continue;
      }
    }

    if (ch === '/' && canStartRegexLiteral(src, i, lastToken)) {
      i += 1;
      let inClass = false;
      while (i < len) {
        if (src[i] === '\\' && i + 1 < len) {
          i += 2;
          continue;
        }
        if (src[i] === '[') inClass = true;
        else if (src[i] === ']') inClass = false;
        else if (src[i] === '/' && !inClass) {
          i += 1;
          break;
        } else if (src[i] === '\n') {
          break;
        }
        i += 1;
      }
      while (i < len && /[a-z]/i.test(src[i])) i += 1;
      lastToken = 'literal';
      continue;
    }

    if (ch === '=' && next === '>') {
      lastToken = '=>';
      i += 2;
      continue;
    }

    if ((ch === '+' && next === '+') || (ch === '-' && next === '-')) {
      lastToken = ch + next;
      i += 2;
      continue;
    }

    if (ch === openChar) {
      depth += 1;
      if (ch === '(') parenStack.push(STMT_PAREN_KEYWORDS.has(lastToken));
      lastToken = ch;
      i += 1;
      continue;
    }
    if (ch === closeChar) {
      depth -= 1;
      if (depth === 0) return i;
      if (ch === ')') {
        const isStmtParen = parenStack.length > 0 ? parenStack.pop() : false;
        lastToken = isStmtParen ? 'stmt_paren' : ')';
      } else {
        lastToken = ch;
      }
      i += 1;
      continue;
    }

    if (/[A-Za-z_$]/.test(ch)) {
      const start = i;
      i += 1;
      while (i < len && /[A-Za-z0-9_$]/.test(src[i])) i += 1;
      const word = src.slice(start, i);
      lastToken = lastToken === '.' ? 'prop' : word;
      continue;
    }

    if (/[0-9]/.test(ch)) {
      i += 1;
      while (i < len && /[0-9A-Za-z_.]/.test(src[i])) i += 1;
      lastToken = 'number';
      continue;
    }

    if (ch === '(') {
      parenStack.push(STMT_PAREN_KEYWORDS.has(lastToken));
      lastToken = '(';
    } else if (ch === ')') {
      const isStmtParen = parenStack.length > 0 ? parenStack.pop() : false;
      lastToken = isStmtParen ? 'stmt_paren' : ')';
    } else if (!/\s/.test(ch)) {
      lastToken = ch;
    }
    i += 1;
  }

  return -1;
}

export function stripTomlComment(line) {
  let inSingle = false;
  let inDouble = false;
  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i];
    if (ch === '\\' && inDouble) {
      i += 1;
      continue;
    }
    if (ch === "'" && !inDouble) inSingle = !inSingle;
    else if (ch === '"' && !inSingle) inDouble = !inDouble;
    else if (ch === '#' && !inSingle && !inDouble) return line.slice(0, i);
  }
  return line;
}

function skipRustStringOrComment(src, i) {
  const len = src.length;
  const ch = src[i];
  const next = i + 1 < len ? src[i + 1] : '';

  if (ch === '/' && next === '/') {
    let j = i + 2;
    while (j < len && src[j] !== '\n') j += 1;
    return j;
  }
  if (ch === '/' && next === '*') {
    let j = i + 2;
    let depth = 1;
    while (j < len && depth > 0) {
      if (src[j] === '/' && j + 1 < len && src[j + 1] === '*') {
        depth += 1;
        j += 2;
      } else if (src[j] === '*' && j + 1 < len && src[j + 1] === '/') {
        depth -= 1;
        j += 2;
      } else {
        j += 1;
      }
    }
    return j;
  }
  if (
    (ch === 'r' || ((ch === 'b' || ch === 'c') && next === 'r')) &&
    (i === 0 || !/[A-Za-z0-9_]/.test(src[i - 1]))
  ) {
    let j = ch === 'r' ? i + 1 : i + 2;
    let hashes = 0;
    while (j < len && src[j] === '#') {
      hashes += 1;
      j += 1;
    }
    if (j < len && src[j] === '"') {
      j += 1;
      const closer = `"${'#'.repeat(hashes)}`;
      const closeIdx = src.indexOf(closer, j);
      return closeIdx >= 0 ? closeIdx + closer.length : len;
    }
  }
  if (
    ch === '"' ||
    ((ch === 'b' || ch === 'c') && next === '"' && (i === 0 || !/[A-Za-z0-9_]/.test(src[i - 1])))
  ) {
    let j = ch === '"' ? i + 1 : i + 2;
    while (j < len) {
      if (src[j] === '\\' && j + 1 < len) {
        j += 2;
        continue;
      }
      if (src[j] === '"') return j + 1;
      j += 1;
    }
    return len;
  }
  if (ch === "'") {
    if (i + 2 < len && src[i + 1] === '\\') {
      let j = i + 3;
      while (j < len && src[j] !== "'" && src[j] !== '\n') j += 1;
      return j < len && src[j] === "'" ? j + 1 : i + 1;
    }
    if (i + 2 < len && src[i + 1] !== "'" && src[i + 2] === "'") {
      return i + 3;
    }
  }
  return i;
}

function readBalancedRustGroup(src, openIdx, openChar, closeChar) {
  const len = src.length;
  let depth = 0;
  let i = openIdx;
  while (i < len) {
    const skipped = skipRustStringOrComment(src, i);
    if (skipped > i) {
      i = skipped;
      continue;
    }
    if (src[i] === openChar) depth += 1;
    else if (src[i] === closeChar) {
      depth -= 1;
      if (depth === 0) return i;
    }
    i += 1;
  }
  return -1;
}

export function stripRustCfgTestItems(src) {
  const len = src.length;
  const out = [];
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
        const attrInner = src.slice(i + 2, endBracket).trim();
        if (/^cfg\s*\(\s*test\s*\)$/.test(attrInner)) {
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
              const closeDelim = src[j] === '(' ? ')' : ']';
              const closeGroup = readBalancedRustGroup(src, j, src[j], closeDelim);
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
          for (let k = i; k < j; k += 1) {
            out.push(src[k] === '\n' ? '\n' : ' ');
          }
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

function resolveTsExportName(tsPayloads, rustIdent) {
  const combined = tsPayloads.join(', ');
  if (!/\bexport\b/.test(combined)) return null;
  const exportToMatch = /export_to\s*=\s*"([^"]+)"/.exec(combined);
  if (exportToMatch && exportToMatch[1].endsWith('.ts')) {
    return path.basename(exportToMatch[1], '.ts');
  }
  const renameMatch = /\brename\s*=\s*"([^"]+)"/.exec(combined);
  if (renameMatch) return renameMatch[1];
  return rustIdent;
}

export function extractRustTsExportsFromSource(content) {
  const prod = stripRustCfgTestItems(content);
  const exported = new Set();
  const len = prod.length;
  let i = 0;
  let pendingTsPayloads = [];

  const skipWsAndComments = (pos) => {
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
        // Standalone plugin contracts may depend on ts-rs only in dev builds.
        const attr = /^cfg_attr\s*\(\s*test\s*,\s*(ts\s*\([\s\S]*\))\s*\)$/.exec(inner)?.[1] ?? inner;
        if (attr.startsWith('ts(') && attr.endsWith(')')) {
          pendingTsPayloads.push(attr.slice(3, -1));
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
      let j = skipWsAndComments(i + 3);
      if (prod[j] === '(') {
        const closeVis = readBalancedRustGroup(prod, j, '(', ')');
        if (closeVis > j) j = skipWsAndComments(closeVis + 1);
      }
      const kindMatch = /^(struct|enum|type)\b/.exec(prod.slice(j));
      if (kindMatch) {
        j = skipWsAndComments(j + kindMatch[1].length);
        const identMatch = /^([A-Za-z_][A-Za-z0-9_]*)/.exec(prod.slice(j));
        if (identMatch) {
          if (pendingTsPayloads.length > 0) {
            const resolved = resolveTsExportName(pendingTsPayloads, identMatch[1]);
            if (resolved) exported.add(resolved);
          }
          pendingTsPayloads = [];
          i = j + identMatch[1].length;
          continue;
        }
      }
      pendingTsPayloads = [];
      i += 3;
      continue;
    }

    const skipped = skipRustStringOrComment(prod, i);
    if (skipped > i) {
      pendingTsPayloads = [];
      i = skipped;
      continue;
    }

    if (/[A-Za-z_]/.test(prod[i])) {
      while (i < len && /[A-Za-z0-9_]/.test(prod[i])) i += 1;
      pendingTsPayloads = [];
      continue;
    }

    pendingTsPayloads = [];
    i += 1;
  }

  return exported;
}
