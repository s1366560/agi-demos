import fs from 'node:fs';
import path from 'node:path';

export const DYNAMIC_CSS_PREFIXES = ['handle-', 'todo-status-', 'preview-'];

function walkFiles(dir, predicate, out = []) {
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === 'node_modules' || entry.name === 'generated' || entry.name === 'dist') {
        continue;
      }
      walkFiles(full, predicate, out);
    } else if (!predicate || predicate(full)) {
      out.push(full);
    }
  }
  return out;
}

function isTestCodeFile(srcRoot, filePath) {
  const rel = path.relative(srcRoot, filePath);
  return (
    /\.(test|spec)\.[cm]?[jt]sx?$/.test(filePath) ||
    /(^|[\\/])(__tests__|__probes__|__dbg__|test|tests)([\\/])/.test(rel) ||
    /(^|[\\/])(setupTests|test-setup|testUtils|test-utils)\.[jt]sx?$/.test(rel)
  );
}

function lineNumberAt(text, index) {
  let line = 1;
  for (let i = 0; i < index && i < text.length; i += 1) {
    if (text.charCodeAt(i) === 10) line += 1;
  }
  return line;
}

function stripCssCommentsPreserveNewlines(src) {
  const out = [];
  let i = 0;
  let inQuote = null;
  while (i < src.length) {
    const ch = src[i];
    if (inQuote) {
      out.push(ch);
      if (ch === '\\' && i + 1 < src.length) {
        out.push(src[i + 1]);
        i += 2;
        continue;
      }
      if (ch === inQuote) inQuote = null;
      i += 1;
      continue;
    }
    if (ch === '"' || ch === "'") {
      inQuote = ch;
      out.push(ch);
      i += 1;
      continue;
    }
    if (ch === '/' && src[i + 1] === '*') {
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
    out.push(ch);
    i += 1;
  }
  return out.join('');
}

function splitTopLevelCommas(selectorText) {
  const parts = [];
  let start = 0;
  let paren = 0;
  let bracket = 0;
  let quote = null;
  for (let i = 0; i < selectorText.length; i += 1) {
    const ch = selectorText[i];
    if (quote) {
      if (ch === '\\') {
        i += 1;
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === '(') {
      paren += 1;
    } else if (ch === ')') {
      paren = Math.max(0, paren - 1);
    } else if (ch === '[') {
      bracket += 1;
    } else if (ch === ']') {
      bracket = Math.max(0, bracket - 1);
    } else if (ch === ',' && paren === 0 && bracket === 0) {
      const part = selectorText.slice(start, i).trim();
      if (part) parts.push(part);
      start = i + 1;
    }
  }
  const tail = selectorText.slice(start).trim();
  if (tail) parts.push(tail);
  return parts;
}

function stripQuotedAndAttr(selector) {
  let out = '';
  let i = 0;
  let bracket = 0;
  let quote = null;
  while (i < selector.length) {
    const ch = selector[i];
    if (quote) {
      if (ch === '\\') {
        i += 2;
        continue;
      }
      if (ch === quote) quote = null;
      i += 1;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      i += 1;
      continue;
    }
    if (ch === '[') {
      bracket += 1;
      i += 1;
      continue;
    }
    if (ch === ']') {
      bracket = Math.max(0, bracket - 1);
      i += 1;
      continue;
    }
    if (bracket === 0) out += ch;
    i += 1;
  }
  return out;
}

function extractClassNames(selector) {
  const cleaned = stripQuotedAndAttr(selector);
  const names = [];
  for (const m of cleaned.matchAll(/\.(-?[a-zA-Z_][\w-]*)/g)) {
    names.push(m[1]);
  }
  return names;
}

function parseDeclarations(blockText, blockStartOffset, fullSource) {
  const decls = [];
  let start = 0;
  let paren = 0;
  let quote = null;
  const pushDecl = (endIdx) => {
    const raw = blockText.slice(start, endIdx);
    const trimmed = raw.trim();
    if (!trimmed) return;
    const colon = raw.indexOf(':');
    if (colon < 0) return;
    const prop = raw.slice(0, colon).trim();
    const value = raw.slice(colon + 1).trim();
    if (!prop) return;
    const leadingWs = raw.length - raw.trimStart().length;
    const line = lineNumberAt(fullSource, blockStartOffset + start + leadingWs);
    decls.push({ prop, value, line });
  };
  for (let i = 0; i < blockText.length; i += 1) {
    const ch = blockText[i];
    if (quote) {
      if (ch === '\\') {
        i += 1;
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === '(') {
      paren += 1;
    } else if (ch === ')') {
      paren = Math.max(0, paren - 1);
    } else if (ch === ';' && paren === 0) {
      pushDecl(i);
      start = i + 1;
    }
  }
  pushDecl(blockText.length);
  return decls;
}

function findMatchingBrace(src, openIdx) {
  let depth = 0;
  let quote = null;
  for (let i = openIdx; i < src.length; i += 1) {
    const ch = src[i];
    if (quote) {
      if (ch === '\\') {
        i += 1;
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === '{') {
      depth += 1;
    } else if (ch === '}') {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function parseCss(rawText) {
  const src = stripCssCommentsPreserveNewlines(rawText);
  const rules = [];
  const decls = [];

  function walkBlock(startIdx, endIdx, ctxStack, inKeyframes) {
    let i = startIdx;
    let quote = null;
    while (i < endIdx) {
      while (i < endIdx && /\s/.test(src[i])) i += 1;
      if (i >= endIdx) break;

      const headerStart = i;
      let paren = 0;
      let bracket = 0;
      let delimIdx = -1;
      let delimChar = '';

      while (i < endIdx) {
        const ch = src[i];
        if (quote) {
          if (ch === '\\') {
            i += 2;
            continue;
          }
          if (ch === quote) quote = null;
          i += 1;
          continue;
        }
        if (ch === '"' || ch === "'") {
          quote = ch;
          i += 1;
          continue;
        }
        if (ch === '(') paren += 1;
        else if (ch === ')') paren = Math.max(0, paren - 1);
        else if (ch === '[') bracket += 1;
        else if (ch === ']') bracket = Math.max(0, bracket - 1);
        else if ((ch === '{' || ch === ';') && paren === 0 && bracket === 0) {
          delimIdx = i;
          delimChar = ch;
          break;
        }
        i += 1;
      }

      if (delimIdx < 0) break;
      const header = src.slice(headerStart, delimIdx).trim();

      if (delimChar === ';') {
        i = delimIdx + 1;
        continue;
      }

      const closeIdx = findMatchingBrace(src, delimIdx);
      if (closeIdx < 0 || closeIdx > endIdx) break;

      const bodyStart = delimIdx + 1;
      const bodyEnd = closeIdx;
      const line = lineNumberAt(src, headerStart);

      if (header.startsWith('@')) {
        const m = /^@([a-zA-Z0-9_-]+)\s*([\s\S]*)$/.exec(header);
        const atName = m ? m[1].toLowerCase() : '';
        const atParams = m ? m[2].replace(/\s+/g, ' ').trim() : '';
        const isKf = inKeyframes || /keyframes$/.test(atName);
        if (atName === 'font-face' || atName === 'page' || atName === 'property') {
          const parsed = parseDeclarations(src.slice(bodyStart, bodyEnd), bodyStart, src);
          for (const d of parsed) decls.push(d);
        } else {
          const label = atParams ? `@${atName} ${atParams}` : `@${atName}`;
          walkBlock(bodyStart, bodyEnd, [...ctxStack, label], isKf);
        }
      } else {
        const selectors = splitTopLevelCommas(header);
        const bodyText = src.slice(bodyStart, bodyEnd);
        const parsed = parseDeclarations(bodyText, bodyStart, src);
        for (const d of parsed) decls.push(d);
        rules.push({
          selector: header,
          selectors,
          line,
          ctx: ctxStack.join(' | '),
          inKeyframes,
        });
      }
      i = closeIdx + 1;
    }
  }

  walkBlock(0, src.length, [], false);
  return { rules, decls };
}

function normSelector(sel) {
  return sel.replace(/\s+/g, ' ').trim();
}

function stripStrings(value) {
  return value.replace(/"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/g, '""');
}

function extractTsxInlineStyleBlocks(src) {
  const blocks = [];
  const re = /\bstyle\s*=\s*\{\{/g;
  let match;
  while ((match = re.exec(src)) !== null) {
    // Open brace of the object literal `{ ... }` inside `style={{ ... }}`
    const objOpenIdx = match.index + match[0].length - 1;
    let depth = 0;
    let quote = null;
    let i = objOpenIdx;
    for (; i < src.length; i += 1) {
      const ch = src[i];
      if (quote) {
        if (ch === '\\') {
          i += 1;
          continue;
        }
        if (ch === quote) quote = null;
        continue;
      }
      if (ch === '/' && src[i + 1] === '/') {
        while (i < src.length && src[i] !== '\n') i += 1;
        continue;
      }
      if (ch === '/' && src[i + 1] === '*') {
        i += 2;
        while (i < src.length && !(src[i] === '*' && src[i + 1] === '/')) i += 1;
        i += 1;
        continue;
      }
      if (ch === '"' || ch === "'" || ch === '`') {
        quote = ch;
        continue;
      }
      if (ch === '{') {
        depth += 1;
      } else if (ch === '}') {
        depth -= 1;
        if (depth === 0) break;
      }
    }
    if (depth === 0 && i > objOpenIdx) {
      blocks.push({
        startOffset: objOpenIdx,
        text: src.slice(objOpenIdx, i + 1),
      });
      re.lastIndex = i + 1;
    }
  }
  return blocks;
}

export function checkCssHygiene(repoRoot) {
  const webRoot = path.join(repoRoot, 'apps/web');
  const srcRoot = path.join(webRoot, 'src');
  const failures = [];

  if (!fs.existsSync(srcRoot)) {
    return {
      ok: false,
      summary: 'apps/web/src missing',
      failures: ['apps/web/src directory not found'],
    };
  }

  const scanRoots = [srcRoot, path.join(repoRoot, 'packages/ui-primitives/src')];
  const pluginsRoot = path.join(repoRoot, 'plugins');
  if (fs.existsSync(pluginsRoot)) {
    for (const entry of fs.readdirSync(pluginsRoot, { withFileTypes: true })) {
      if (!entry.isDirectory()) continue;
      const uiSrc = path.join(pluginsRoot, entry.name, 'ui/src');
      if (fs.existsSync(uiSrc)) scanRoots.push(uiSrc);
    }
  }

  const allFiles = scanRoots.flatMap((root) => (fs.existsSync(root) ? walkFiles(root) : []));
  const cssFiles = allFiles.filter((f) => f.endsWith('.css')).sort();
  const moduleFiles = cssFiles.filter((f) => f.endsWith('.module.css'));
  const globalFiles = cssFiles.filter((f) => !f.endsWith('.module.css'));
  const tsxFiles = allFiles
    .filter((f) => f.endsWith('.tsx') && !isTestCodeFile(repoRoot, f))
    .sort();
  const codeFiles = allFiles.filter((f) => /\.(tsx?|html)$/.test(f) && !isTestCodeFile(repoRoot, f));
  const indexHtml = path.join(webRoot, 'index.html');
  if (fs.existsSync(indexHtml)) codeFiles.push(indexHtml);

  const relRepo = (f) => path.relative(repoRoot, f).split(path.sep).join('/');
  const tokensRel = 'apps/web/src/styles/tokens.css';

  const parsedMap = new Map();
  const definedVars = new Set();

  for (const file of cssFiles) {
    const raw = fs.readFileSync(file, 'utf8');
    const parsed = parseCss(raw);
    parsedMap.set(file, parsed);
    for (const d of parsed.decls) {
      if (d.prop.startsWith('--')) definedVars.add(d.prop);
    }
  }

  for (const cf of codeFiles) {
    const content = fs.readFileSync(cf, 'utf8');
    for (const m of content.matchAll(/['"](--[A-Za-z0-9_-]+)['"]\s*:/g)) {
      definedVars.add(m[1]);
    }
    for (const m of content.matchAll(/setProperty\s*\(\s*['"](--[A-Za-z0-9_-]+)['"]/g)) {
      definedVars.add(m[1]);
    }
  }

  const rawColorHexRe = /#(?:[0-9a-fA-F]{3,4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})\b/;
  const rawColorFnRe = /(?<![A-Za-z0-9_-])(?:rgba?|hsla?)\s*\(/i;

  for (const file of cssFiles) {
    const rpath = relRepo(file);
    const { decls } = parsedMap.get(file);

    // 1. Raw color ban outside tokens.css
    if (rpath !== tokensRel) {
      for (const d of decls) {
        const val = stripStrings(d.value);
        if (rawColorHexRe.test(val) || rawColorFnRe.test(val)) {
          failures.push(`raw color outside tokens.css: ${rpath}:${d.line} (${d.prop}: ${d.value})`);
        }
      }
    }

    // 2. Undefined var(--*) ban
    for (const d of decls) {
      for (const m of d.value.matchAll(/var\(\s*(--[A-Za-z0-9_-]+)/g)) {
        if (!definedVars.has(m[1])) {
          failures.push(`undefined CSS variable: ${rpath}:${d.line} var(${m[1]})`);
        }
      }
    }
  }

  // 3. TSX inline style={{ ... }} raw color & undefined var(--*) ban
  const tsxRawColorRe =
    /(?<!&)#(?:[0-9a-fA-F]{3,4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})\b|(?<![A-Za-z0-9_-])(?:rgba?|hsla?)\s*\([^)]*\)/gi;

  for (const file of tsxFiles) {
    const rpath = relRepo(file);
    const content = fs.readFileSync(file, 'utf8');
    const blocks = extractTsxInlineStyleBlocks(content);
    for (const block of blocks) {
      // Mask data: URIs so embedded SVG data URLs are not treated as raw colors
      const sanitized = block.text.replace(/data:image\/[^'"`)\s]+/gi, (m) => ' '.repeat(m.length));
      for (const m of sanitized.matchAll(tsxRawColorRe)) {
        const line = lineNumberAt(content, block.startOffset + (m.index ?? 0));
        failures.push(`raw color in TSX inline style: ${rpath}:${line} (${m[0]})`);
      }
      for (const m of sanitized.matchAll(/var\(\s*(--[A-Za-z0-9_-]+)/g)) {
        if (!definedVars.has(m[1])) {
          const line = lineNumberAt(content, block.startOffset + (m.index ?? 0));
          failures.push(`undefined CSS variable in TSX inline style: ${rpath}:${line} var(${m[1]})`);
        }
      }
    }
  }

  return {
    ok: failures.length === 0,
    summary: `${cssFiles.length} CSS files (${globalFiles.length} global, ${moduleFiles.length} modules), ${tsxFiles.length} TSX files, ${definedVars.size} tokens`,
    failures,
  };
}
