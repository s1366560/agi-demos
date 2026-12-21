// Phase 5 UI/UX, plugin UI, primitives, and live layout-columns contract
// audit helpers. Re-exports auditAllPluginI18n from phase_audits_i18n.mjs.
// Pure Node 22 ESM, zero external dependencies.
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import {
  extractNamedFunctionBody,
  readDirStripped,
  readFileOrEmpty,
  skipQuotedString,
  splitTopLevelArgs,
} from './phase_audits.mjs';
import { findMatchingDelimiter, stripTomlComment } from './source_parsers.mjs';
import {
  findWebHostImportViolations,
  stripJsComments,
  walkFiles,
} from './static_audit.mjs';

export { auditAllPluginI18n } from './phase_audits_i18n.mjs';

const HITL_IDENT_RE = /(?:ApprovalCard|approval|hitl|awaiting|gate|pending|takeover|blocking|plan)/i;
const HEADER_EXCLUDED_FILES = new Set(['HostBootstrap.tsx', 'SettingsModal.tsx']);
const STMT_START_KW_RE = /^(?:const|let|var|if|else|return|throw|for|while|switch|try|break|continue|function)\b/;
const EXPR_CONT_KW_RE = /^(?:in|instanceof|as|satisfies)\b/;
const PREFIX_EXPR_KW_RE = /(?:^|[^A-Za-z0-9_$.])(?:typeof|void|delete|new|await|yield|in|instanceof|as|satisfies)$/;
const MODEL_SELECTOR_TESTID_RE = /\bdata-testid\s*=\s*(?:['"]composer-model-selector['"]|\{\s*['"`]composer-model-selector['"`]\s*\})/;

function readTomlStripped(filePath) {
  return readFileOrEmpty(filePath).split(/\r?\n/).map((l) => stripTomlComment(l)).join('\n');
}

function extractJsxOpeningTag(src, tagName, needle) {
  const esc = tagName.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const re = new RegExp(`<${esc}(?=[\\s/>])`, 'g');
  let m;
  while ((m = re.exec(src)) !== null) {
    let i = m.index + m[0].length;
    while (i < src.length) {
      const ch = src[i];
      if (ch === '"' || ch === "'") { i = skipQuotedString(src, i); continue; }
      if (ch === '{') {
        const close = findMatchingDelimiter(src, i, '{', '}');
        if (close < 0) break;
        i = close + 1;
        continue;
      }
      if (ch === '>') {
        const tag = src.slice(m.index, i + 1);
        if (!needle || (needle instanceof RegExp ? needle.test(tag) : tag.includes(needle))) return tag;
        break;
      }
      i += 1;
    }
  }
  return null;
}

function extractJsxAttrExpr(tag, attrName) {
  const re = new RegExp(`^${attrName}\\s*=\\s*\\{`);
  for (let i = 1; i < tag.length; i += 1) {
    const ch = tag[i];
    if (ch === "'" || ch === '"' || ch === '`') { i = skipQuotedString(tag, i) - 1; continue; }
    if (ch === '{') { const cb = findMatchingDelimiter(tag, i, '{', '}'); i = cb >= 0 ? cb : tag.length; continue; }
    if (ch === attrName[0] && /[\s"'}]/.test(tag[i - 1])) {
      const m = re.exec(tag.slice(i));
      if (!m) continue;
      const ob = i + m[0].length - 1, cb = findMatchingDelimiter(tag, ob, '{', '}');
      return cb > ob ? tag.slice(ob + 1, cb) : null;
    }
  }
  return null;
}

function extractReturnExpr(src, startIdx) {
  let i = startIdx;
  while (i < src.length) {
    const ch = src[i];
    if (ch === "'" || ch === '"' || ch === '`') { i = skipQuotedString(src, i); continue; }
    if (ch === '(' || ch === '[' || ch === '{') {
      const close = findMatchingDelimiter(src, i, ch, ch === '(' ? ')' : ch === '[' ? ']' : '}');
      i = close >= 0 ? close + 1 : src.length;
      continue;
    }
    if (ch === ';' || ch === '}') return src.slice(startIdx, i);
    if (ch === '\n') {
      let j = i + 1, k = i - 1;
      while (j < src.length && /\s/.test(src[j])) j += 1;
      const head = src.slice(j, j + 24);
      if (STMT_START_KW_RE.test(head)) return src.slice(startIdx, i);
      while (k >= startIdx && /\s/.test(src[k])) k -= 1;
      const tail = k >= startIdx ? src.slice(Math.max(startIdx, k - 16), k + 1) : '';
      if (tail && /[A-Za-z0-9_$'"`)\]}]$/.test(tail) && !PREFIX_EXPR_KW_RE.test(tail)
        && /^[A-Za-z_$]/.test(head) && !EXPR_CONT_KW_RE.test(head)) return src.slice(startIdx, i);
      i = j; continue;
    }
    if (ch === 'r' && src.startsWith('return', i) && (i === startIdx || !/[A-Za-z0-9_$.]/.test(src[i - 1])) && !/[A-Za-z0-9_$]/.test(src[i + 6] || '')) {
      return src.slice(startIdx, i);
    }
    i += 1;
  }
  return src.slice(startIdx);
}

function hasPlusCommandsMenu(composerSrc) {
  const branchRe = /\bif\s*\(\s*activeMode\s*===\s*['"]plus['"]\s*\)\s*(return\b|\{)/g;
  let matchedBranch = false;
  let m;
  while ((m = branchRe.exec(composerSrc)) !== null) {
    matchedBranch = true;
    const expr = m[1] === '{'
      ? (() => {
          const ob = m.index + m[0].length - 1;
          const cb = findMatchingDelimiter(composerSrc, ob, '{', '}');
          return cb > ob ? composerSrc.slice(ob + 1, cb) : '';
        })()
      : extractReturnExpr(composerSrc, m.index + m[0].length);
    if (/['"]add['"]/.test(expr) && /['"]commands['"]/.test(expr)) return true;
  }
  if (matchedBranch) return false;
  const buildIdx = composerSrc.search(/\bbuildCommandItems\s*\(/);
  if (buildIdx >= 0) {
    const fm = /\.filter\s*\(/.exec(composerSrc.slice(buildIdx));
    if (fm) {
      const op = buildIdx + fm.index + fm[0].length - 1;
      const cp = findMatchingDelimiter(composerSrc, op, '(', ')');
      if (cp > op) {
        const body = composerSrc.slice(op + 1, cp);
        return /activeMode\s*===\s*['"]plus['"]/.test(body) && /['"]add['"]/.test(body) && /['"]commands['"]/.test(body);
      }
    }
    return false;
  }
  const plusMatch = /activeMode\s*===\s*['"]plus['"]/.exec(composerSrc);
  return Boolean(plusMatch && /['"]commands['"]/.test(composerSrc.slice(plusMatch.index, plusMatch.index + 240)));
}

function hasCatchBlockMatching(src, re) {
  for (const m of src.matchAll(/\bcatch\s*(?:\([^)]*\)\s*)?\{/g)) {
    const ob = m.index + m[0].length - 1;
    const cb = findMatchingDelimiter(src, ob, '{', '}');
    if (cb > ob && re.test(src.slice(ob + 1, cb))) return true;
  }
  for (const m of src.matchAll(/\.\s*catch\s*\(/g)) {
    const op = m.index + m[0].length - 1;
    const cp = findMatchingDelimiter(src, op, '(', ')');
    if (cp > op && re.test(src.slice(op + 1, cp))) return true;
  }
  return false;
}

function isUnescaped(src, idx) {
  let bs = 0;
  while (idx - 1 - bs >= 0 && src[idx - 1 - bs] === '\\') bs += 1;
  return bs % 2 === 0;
}

function skipQuotedBackward(src, idx) {
  const q = src[idx];
  if (!isUnescaped(src, idx)) return idx - 1;
  if (/[A-Za-z0-9_$]/.test(src[idx + 1] || '') && !(q !== '`' && /^in\b/.test(src.slice(idx + 1, idx + 4)))) return idx - 1;
  if (q === '`') {
    for (let j = idx - 1; j >= 0; j -= 1) if (src[j] === '`' && isUnescaped(src, j)) return j - 1;
    return idx - 1;
  }
  const lineStart = src.lastIndexOf('\n', idx - 1) + 1;
  let inTag = false, tagClose = false, jsxDepth = 0, exprDepth = 0;
  for (let k = lineStart; k <= idx; k += 1) {
    const c = src[k];
    if (jsxDepth > 0 && !inTag && exprDepth === 0) {
      if (c === '{') exprDepth = 1;
      else if (c === '<') { inTag = true; tagClose = src[k + 1] === '/'; }
      continue;
    }
    if (exprDepth > 0 && (c === '{' || c === '}')) { exprDepth += c === '{' ? 1 : -1; continue; }
    if (inTag && exprDepth === 0 && c === '{') { exprDepth = 1; continue; }
    if (c === "'" || c === '"') {
      if (k === lineStart || !/[A-Za-z0-9_$)\]]/.test(src[k - 1])) {
        const end = skipQuotedString(src, k), close = end - 1;
        if (!src.slice(k, close).includes('\n')) {
          if (close === idx && src[close] === q) return k - 1;
          if (close > idx && src[close] === c) return idx - 1;
          if (close < idx && src[close] === c) { k = end - 1; continue; }
        }
      }
      continue;
    }
    if (c === '`') { const end = skipQuotedString(src, k); if (end <= idx) k = end - 1; continue; }
    if (inTag && exprDepth === 0 && c === '>') {
      inTag = false;
      jsxDepth = tagClose ? Math.max(0, jsxDepth - 1) : jsxDepth + (src[k - 1] !== '/' ? 1 : 0);
    } else if (!inTag && jsxDepth === 0 && c === '<' && /^<\/?(?:[A-Za-z][A-Za-z0-9_.-]*|>)/.test(src.slice(k, k + 32))) {
      const prev = src.slice(lineStart, k).trimEnd();
      if (!prev || /[({[?:=,!&|>+*/%-]$/.test(prev) || /\b(?:return|else|case|yield|await)$/.test(prev)) {
        inTag = true; tagClose = src[k + 1] === '/';
      }
    }
  }
  return idx - 1;
}

function isComposerDockHitlGated(workbenchSrc) {
  const dockMatch = /<ComposerDock\b/.exec(workbenchSrc);
  if (!dockMatch) return false;
  let pos = dockMatch.index - 1;

  // Walk backwards over whitespace, '(', '<>', and single opening wrapper tags
  while (pos >= 0) {
    while (pos >= 0 && /\s/.test(workbenchSrc[pos])) pos -= 1;
    if (pos < 0) break;
    if (workbenchSrc[pos] === '(') {
      pos -= 1;
      continue;
    }
    if (workbenchSrc[pos] === '>') {
      const lt = workbenchSrc.lastIndexOf('<', pos);
      if (lt < 0) break;
      const tag = workbenchSrc.slice(lt, pos + 1);
      if (tag.startsWith('</') || tag.endsWith('/>')) break;
      if (/^<(?:>|(?:div|section|main|footer|aside|React\.Fragment|Fragment)\b)/i.test(tag)) {
        pos = lt - 1;
        continue;
      }
      break;
    }
    break;
  }

  // Case A: `cond && <ComposerDock ...>`
  if (pos >= 1 && workbenchSrc[pos] === '&' && workbenchSrc[pos - 1] === '&') {
    let start = pos - 2;
    let depth = 0;
    while (start >= 0) {
      const c = workbenchSrc[start];
      if (c === ')' || c === ']' || c === '}') depth += 1;
      else if (c === '(' || c === '[' || c === '{') {
        if (depth === 0) break;
        depth -= 1;
      } else if (c === ';' && depth === 0) break;
      start -= 1;
    }
    const cond = workbenchSrc.slice(start + 1, pos - 1);
    return HITL_IDENT_RE.test(cond) && /!|===\s*0\b|==\s*0\b|===\s*false\b|===\s*null\b/.test(cond);
  }

  // Case B: `cond ? (<ApprovalCard ... />) : (<ComposerDock ... />)` with zero char limit
  if (pos >= 0 && workbenchSrc[pos] === ':') {
    let i = pos - 1;
    let paren = 0;
    let brace = 0;
    let bracket = 0;
    let ternary = 0;
    while (i >= 0) {
      const c = workbenchSrc[i];
      if (c === "'" || c === '"' || c === '`') { i = skipQuotedBackward(workbenchSrc, i); continue; }
      if (c === ')') paren += 1;
      else if (c === '(') { if (paren === 0) break; paren -= 1; }
      else if (c === '}') brace += 1;
      else if (c === '{') { if (brace === 0) break; brace -= 1; }
      else if (c === ']') bracket += 1;
      else if (c === '[') { if (bracket === 0) break; bracket -= 1; }
      else if (paren === 0 && brace === 0 && bracket === 0) {
        if (c === ':') ternary += 1;
        else if (c === '?') {
          if (workbenchSrc[i + 1] === '.' || workbenchSrc[i + 1] === '?' || workbenchSrc[i - 1] === '?') {
            i -= workbenchSrc[i - 1] === '?' ? 2 : 1;
            continue;
          }
          if (ternary === 0) {
            const trueBranch = workbenchSrc.slice(i + 1, pos);
            let cs = i - 1, cp = 0, cb = 0, ck = 0;
            while (cs >= 0) {
              const ch = workbenchSrc[cs];
              if (ch === "'" || ch === '"' || ch === '`') { cs = skipQuotedBackward(workbenchSrc, cs); continue; }
              if (ch === ')') cp += 1;
              else if (ch === '(') { if (cp === 0) break; cp -= 1; }
              else if (ch === '}') cb += 1;
              else if (ch === '{') { if (cb === 0) break; cb -= 1; }
              else if (ch === ']') ck += 1;
              else if (ch === '[') { if (ck === 0) break; ck -= 1; }
              else if (cp === 0 && cb === 0 && ck === 0) {
                if (ch === ';') break;
                if (ch === '=' && workbenchSrc[cs + 1] !== '=' && workbenchSrc[cs + 1] !== '>' && !/[=!<>]/.test(workbenchSrc[cs - 1] || '')) break;
                if (ch === 'n' && cs >= 5 && workbenchSrc.slice(cs - 5, cs + 1) === 'return'
                  && !/[A-Za-z0-9_$]/.test(workbenchSrc[cs - 6] || '') && !/[A-Za-z0-9_$]/.test(workbenchSrc[cs + 1] || '')) break;
              }
              cs -= 1;
            }
            const condSlice = workbenchSrc.slice(cs + 1, i);
            return HITL_IDENT_RE.test(trueBranch) || HITL_IDENT_RE.test(condSlice);
          }
          ternary -= 1;
        }
      }
      i -= 1;
    }
  }

  // Case C: `return <ComposerDock ...>` or `else { ... <ComposerDock` preceded by HITL `if (...)`
  const beforeShort = workbenchSrc.slice(Math.max(0, pos - 16), pos + 1);
  if (/\b(?:return|else)\b/.test(beforeShort)) {
    const blockStart = Math.max(0, workbenchSrc.lastIndexOf('function ', pos));
    const prior = workbenchSrc.slice(blockStart, pos);
    return /\bif\s*\([^)]*(?:approval|hitl|awaiting|gate|pending|takeover|plan)/i.test(prior) && /ApprovalCard/.test(prior);
  }
  return false;
}

function extractHeaderContext(_repoRoot, hostDir, compDir) {
  const chunks = [];
  const allEntries = [...Object.entries(hostDir.byFile), ...Object.entries(compDir.byFile)]
    .filter(([f]) => !HEADER_EXCLUDED_FILES.has(path.basename(f)));
  const allByBase = new Map(allEntries.map(([f, v]) => [path.basename(f, path.extname(f)), v.stripped]));
  const seen = new Set(['HostAppShell', 'HostBootstrap', 'SettingsModal']);
  const resolveComponent = (name, fileSrc) => {
    if (allByBase.has(name)) { const b = allByBase.get(name); return { body: b, owner: b }; }
    const local = fileSrc ? extractNamedFunctionBody(fileSrc, name) : null;
    if (local) return { body: local, owner: fileSrc };
    for (const [, v] of allEntries) {
      if (v.stripped === fileSrc || !v.stripped.includes(name)) continue;
      const body = extractNamedFunctionBody(v.stripped, name);
      if (body) return { body, owner: v.stripped };
    }
    return null;
  };
  const expandChildren = (src, fileSrc, depth) => {
    if (depth <= 0) return;
    for (const m of src.matchAll(/<([A-Z][A-Za-z0-9_]*)\b/g)) {
      const name = m[1];
      if (seen.has(name)) continue;
      const resolved = resolveComponent(name, fileSrc);
      if (!resolved) continue;
      seen.add(name);
      chunks.push(resolved.body);
      expandChildren(resolved.body, resolved.owner, depth - 1);
    }
  };
  const scanFiles = (byFile) => {
    for (const [f, v] of Object.entries(byFile)) {
      if (HEADER_EXCLUDED_FILES.has(path.basename(f))) continue;
      for (const hm of v.stripped.matchAll(/<header\b[^>]*>[\s\S]*?<\/header>/g)) {
        chunks.push(hm[0]);
        expandChildren(hm[0], v.stripped, 2);
      }
    }
  };
  scanFiles(hostDir.byFile);
  scanFiles(compDir.byFile);
  return chunks.join('\n');
}

export function auditPhase5NavigationAndShell(repoRoot) {
  const failures = [];
  const hostPurity = findWebHostImportViolations(repoRoot);
  if (hostPurity.violations.length > 0) failures.push(`F5.1a: web-host import purity violations (${hostPurity.violations.length})`);

  const pluginsRoot = path.join(repoRoot, 'plugins');
  if (!fs.existsSync(pluginsRoot)) {
    failures.push('F5.1a: plugins/ directory missing');
    return { ok: false, failures, seenNavGroups: [], checkedCompFiles: 0 };
  }
  const seenNavGroups = new Set();
  for (const entry of fs.readdirSync(pluginsRoot, { withFileTypes: true })) {
    if (!entry.isDirectory() || !entry.name.startsWith('agistack.')) continue;
    const clean = readTomlStripped(path.join(pluginsRoot, entry.name, 'agistack-plugin.toml'));
    for (const m of clean.matchAll(/nav_group\s*=\s*['"]([a-z-]+)['"]/g)) seenNavGroups.add(m[1]);
  }
  for (const requiredGroup of ['work', 'automations', 'environment', 'insights']) {
    if (!seenNavGroups.has(requiredGroup)) failures.push(`F5.1a: no plugin manifest declares nav_group = "${requiredGroup}"`);
  }

  const hostDir = readDirStripped(path.join(repoRoot, 'apps/web/src/host'));
  const compDir = readDirStripped(path.join(repoRoot, 'apps/web/src/components'));
  const hostAll = hostDir.combined;

  if (/\b(?:moreViewsOpen|hasManyViews)\b|more-views-block/.test(hostAll)) failures.push('F5.1a: HostAppShell still hides views behind collapsed "More views" black hole');
  const hasUrlRouter = /(pushState|replaceState|popstate|hashchange)/.test(hostAll) && /\/automations|automations/.test(hostAll) && /\/environment|environment/.test(hostAll) && /\/insights|insights/.test(hostAll);
  if (!hasUrlRouter) failures.push('F5.1a: apps/web/src/host missing URL router syncing /chat, /automations, /environment, /insights, /plugins, /settings');

  // F5.1b: <SlotHost> decoupling in ClientView.tsx & McpView.tsx / independent skills-rules view
  const clientView = stripJsComments(readFileOrEmpty(path.join(repoRoot, 'apps/web/src/plugins/packages/ClientView.tsx')));
  if (/WorkflowContribution|agistack\.orchestration:schedules/.test(clientView)) failures.push('F5.1b: ClientView.tsx still hardcodes WorkflowContribution / orchestration:schedules coupling');
  const mcpViewPath = path.join(repoRoot, 'apps/web/src/plugins/packages/McpView.tsx');
  if (fs.existsSync(mcpViewPath) && /SkillsPanel|skills-rules/.test(stripJsComments(fs.readFileSync(mcpViewPath, 'utf8')))) {
    failures.push('F5.1b: McpView.tsx still hardcodes SkillsPanel coupling instead of <SlotHost>');
  }
  const orchUi = readDirStripped(path.join(repoRoot, 'plugins/agistack.orchestration/ui/src'));
  const mcpUi = readDirStripped(path.join(repoRoot, 'plugins/agistack.mcp/ui/src'));
  if (!/SlotHost/.test(orchUi.combined)) failures.push('F5.1b: agistack.orchestration/ui must render workflow/automation contributions via <SlotHost>');
  const skillsTomlClean = readTomlStripped(path.join(pluginsRoot, 'agistack.skills-rules/agistack-plugin.toml'));
  if (!/SlotHost/.test(mcpUi.combined) && !/\[\[\s*ui\.views\s*\]\]/.test(skillsTomlClean)) {
    failures.push('F5.1b: agistack.mcp/ui must decouple resources via <SlotHost> or independent [[ui.views]] in agistack.skills-rules');
  }

  // F5.1c: Persistent 3-pill header bar scoped strictly to <header> & its rendered components
  const headerCtx = extractHeaderContext(repoRoot, hostDir, compDir);
  if (!/(attention|AttentionQueue|attentionCount)/i.test(hostAll)) failures.push('F5.1c: host header missing Global Attention Queue pill');
  if (!/(executionTarget|ExecutionTarget|targetMode|execution.*target)/i.test(hostAll)) failures.push('F5.1c: host header missing Execution Target badge');
  if (!/(?:isOnline|reconnecting|connectionState|connState|connectionStatus|online|offline|status-dot|ConnectionPill)/i.test(headerCtx)) {
    failures.push('F5.1c: HostAppShell <header> missing persistent Connection status pill');
  }

  // F5.1d: SIDEBAR_AUTO_COLLAPSE actively wired
  const columnsSrc = stripJsComments(readFileOrEmpty(path.join(repoRoot, 'apps/web/src/host/layout/columns.ts')));
  const autoCollapseRefs = (hostAll.match(/\bSIDEBAR_AUTO_COLLAPSE\b/g) || []).length;
  if (autoCollapseRefs < 2 || !/SIDEBAR_AUTO_COLLAPSE/.test(columnsSrc)) failures.push('F5.1d: SIDEBAR_AUTO_COLLAPSE must be actively wired into layout calculation');

  // F5.1e: Native <dialog> CommandPalette with scrollIntoView & useI18n()
  const cpSrc = stripJsComments(readFileOrEmpty(path.join(repoRoot, 'apps/web/src/components/CommandPalette.tsx')))
    || stripJsComments(readFileOrEmpty(path.join(repoRoot, 'apps/web/src/host/CommandPalette.tsx')));
  if (!cpSrc) {
    failures.push('F5.1e: CommandPalette.tsx not found');
  } else {
    if (!/<dialog\b/.test(cpSrc) || !/showModal\s*\(/.test(cpSrc)) failures.push('F5.1e: CommandPalette must use native <dialog> + showModal()');
    if (!/scrollIntoView\s*\(/.test(cpSrc)) failures.push('F5.1e: CommandPalette must call scrollIntoView() on active item navigation');
    if (!/useI18n\s*\(/.test(cpSrc)) failures.push('F5.1e: CommandPalette must use useI18n()');
    if (/Type a command, tab, or session\.\.\.|No matching commands/.test(cpSrc)) failures.push('F5.1e: CommandPalette still contains hardcoded English placeholder strings');
  }
  return { ok: failures.length === 0, failures, seenNavGroups: [...seenNavGroups], checkedCompFiles: compDir.files.length };
}

export function auditPhase5ChatWorkbench(repoRoot) {
  const failures = [];
  const agentRoot = path.join(repoRoot, 'plugins/agistack.agent-runtime/ui/src');
  const llmComposerRoot = path.join(repoRoot, 'plugins/agistack.llm-router/ui/src/composer');
  const agentUi = readDirStripped(agentRoot);
  const llmComposerUi = readDirStripped(llmComposerRoot);
  const agentFile = (rel) => agentUi.byFile[path.join(agentRoot, rel)]?.stripped ?? '';

  // F5.2a: sessionStore background error retention + per-session status + LRU cap
  const storeSrc = agentFile('sessionStore.ts');
  if (/if\s*\(\s*sid\s*&&\s*sid\s*!==\s*s\.activeSessionId\s*\)\s*return\s+s\s*;/.test(storeSrc)) failures.push('F5.2a: sessionStore.ts still discards background session error frames');
  if (!/awaiting_approval/.test(agentUi.combined) || !/(lru|evict|MAX_CACHED_SESSIONS|MAX_SESSIONS)/i.test(storeSrc)) failures.push('F5.2a: sessionStore must track awaiting_approval status and enforce LRU session cache eviction');

  // F5.2b: Structural HITL takeover + ApprovalCard deny reason + Escape/Enter+IME shortcuts
  const workbenchSrc = agentFile('ChatWorkbench.tsx');
  const approvalSrc = agentFile('ApprovalCard.tsx');
  if (!isComposerDockHitlGated(workbenchSrc)) failures.push('F5.2b: ChatWorkbench.tsx must hide/replace <ComposerDock> when HITL approval is active');
  if (/onResolve\s*\([^)]*['"]deny['"]\s*,\s*['"]Denied in workbench['"]\s*\)/.test(approvalSrc)) failures.push("F5.2b: ApprovalCard.tsx still hardcodes 'Denied in workbench' instead of optional deny reason");
  const inputCount = (approvalSrc.match(/<(?:input|textarea)\b/g) || []).length;
  const approveIdx = approvalSrc.indexOf('approve_once');
  const afterApprove = approveIdx >= 0 ? approvalSrc.slice(approveIdx) : '';
  const hasToolDenyInput = (inputCount >= 2 || /<(?:input|textarea)\b/.test(afterApprove)) && /onResolve\s*\([^)]*['"]deny['"]\s*,\s*[^'"\s)][^)]*\)/.test(approvalSrc);
  if (!hasToolDenyInput) failures.push('F5.2b: ApprovalCard.tsx tool-approval branch must wire optional deny-reason input into onResolve');
  const hasKeyListener = /addEventListener\s*\(\s*['"]keydown['"]|onKeyDown\s*=/.test(approvalSrc);
  const escIdx = approvalSrc.indexOf('Escape');
  const escContext = escIdx >= 0 ? approvalSrc.slice(Math.max(0, escIdx - 320), escIdx + 320) : '';
  if (!hasKeyListener || escIdx === -1 || !/Enter/.test(escContext)) failures.push('F5.2b: ApprovalCard.tsx must handle Enter (approve) and Escape (deny) in a keydown handler');
  else if (!/isComposing|keyCode\s*===?\s*229/.test(escContext)) failures.push('F5.2b: ApprovalCard.tsx keydown handler must guard Enter/Escape shortcuts against IME composition');

  // F5.2c: ModelSelector popover state (not bare onOpenModelsSettings), ContextMeter + '/compact', ComposerDock
  const modelSelSrc = llmComposerUi.byFile[path.join(llmComposerRoot, 'ModelSelector.tsx')]?.stripped ?? '';
  const triggerBtn = extractJsxOpeningTag(modelSelSrc, 'button', MODEL_SELECTOR_TESTID_RE)
    || extractJsxOpeningTag(modelSelSrc, 'Button', MODEL_SELECTOR_TESTID_RE);
  const triggerClick = triggerBtn ? extractJsxAttrExpr(triggerBtn, 'onClick') : null;
  const clickIdent = triggerClick && /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(triggerClick.trim()) ? triggerClick.trim() : null;
  const clickBody = clickIdent && clickIdent !== 'onOpenModelsSettings'
    ? (extractNamedFunctionBody(modelSelSrc, clickIdent) ?? triggerClick) : triggerClick;
  if (clickBody && /\bonOpenModelsSettings\b/.test(clickBody) && !/(?:set(?:Is|Menu|Popover)?Open|toggle)/i.test(clickBody)) {
    failures.push('F5.2c: ModelSelector.tsx trigger button still directly calls onOpenModelsSettings instead of toggling popover');
  }
  const hasPopoverState = /\buseState\b/.test(modelSelSrc) && /\b(?:popover|listbox|dropdown|menu|isOpen|setOpen|setMenuOpen|setPopoverOpen)\b/.test(modelSelSrc);
  if (!hasPopoverState || !/AutoBroker|auto_broker|autoBroker/i.test(llmComposerUi.combined)) failures.push('F5.2c: ModelSelector.tsx must render inline provider/model/AutoBroker popover with local open state');
  if (!/['"`]\/compact['"`]/.test(agentUi.combined) || !/\b(?:ContextMeter|contextWindow|context_window|contextUsage|contextRatio|contextPercent)\b/.test(agentUi.combined)) {
    failures.push("F5.2c: agent-runtime UI must expose ContextMeter with literal '/compact' trigger");
  }
  const composerSrc = agentFile('composer/ComposerDock.tsx');
  if (!hasPlusCommandsMenu(composerSrc)) failures.push("F5.2c: ComposerDock.tsx '+' menu must expose COMMANDS section items alongside add items");
  const hasStreamAttachGuard = /(?:canAttach\s*=[^;\n]*(?:!isStreaming|!steer)|(?:onDrop|onPaste|__attach__)[\s\S]{0,180}(?:isStreaming|steer|canAttach)|type\s*=\s*['"]file['"][\s\S]{0,160}disabled\s*=\s*\{[^}]*(?:isStreaming|steer|canAttach))/.test(composerSrc);
  if (!hasStreamAttachGuard) failures.push('F5.2c: ComposerDock.tsx must disable/guard attachments during active streaming');

  // F5.2d: Failed-turn Retry dead-end removed & ForkSessionRequest at_seq
  if (/turn\.status\s*===\s*['"]failed['"]\s*&&\s*turn\.userMessages\[0\]\?\.operationId\s*\?\s*undefined/.test(workbenchSrc)) failures.push('F5.2d: ChatWorkbench.tsx still disables Retry on failed turns with operationId');
  const forkDto = readFileOrEmpty(path.join(repoRoot, 'packages/plugin-contracts/src/generated/ForkSessionRequest.ts'));
  if (!/\bat_seq\b/.test(forkDto)) failures.push('F5.2d: generated ForkSessionRequest.ts missing at_seq field');
  if (!/at_seq|atSeq/.test(agentUi.combined)) failures.push('F5.2d: agent-runtime UI must pass turn boundary at_seq when forking');
  return { ok: failures.length === 0, failures };
}

export function auditPhase5UiAndPlugins(repoRoot) {
  const nav = auditPhase5NavigationAndShell(repoRoot);
  const chat = auditPhase5ChatWorkbench(repoRoot);
  const failures = [...nav.failures, ...chat.failures];

  // F5.3a: Unified Automations & Runs + Remote Tasks SSE/cancel/approval
  const orchUi = readDirStripped(path.join(repoRoot, 'plugins/agistack.orchestration/ui/src'));
  for (const kind of ['after', 'at', 'every', 'daily', 'weekly', 'cron', 'rrule']) {
    if (!new RegExp(`['"]${kind}['"]`).test(orchUi.combined)) failures.push(`F5.3a: agistack.orchestration/ui missing schedule kind '${kind}'`);
  }
  if (!/\/jobs\b/.test(orchUi.combined) || !/\/goals\b/.test(orchUi.combined)) failures.push('F5.3a: agistack.orchestration/ui must integrate /jobs and /goals');
  const wfUi = readDirStripped(path.join(repoRoot, 'plugins/agistack.workflows/ui/src'));
  if (!/\/runs\b/.test(wfUi.combined) || !/\/cancel\b/.test(wfUi.combined)) failures.push('F5.3a: agistack.workflows/ui must use GET /runs and POST /runs/{id}/cancel');
  const teamUi = readDirStripped(path.join(repoRoot, 'plugins/agistack.subagent-team/ui/src'));
  if (!/(cancel|retry|lineage|inspect|detail)/i.test(teamUi.combined)) failures.push('F5.3a: agistack.subagent-team/ui must support subagent drill-down and cancel/retry');
  const cePkg = readFileOrEmpty(path.join(repoRoot, 'plugins/agistack.cloud-edge/ui/package.json'));
  const ceUi = readDirStripped(path.join(repoRoot, 'plugins/agistack.cloud-edge/ui/src'));
  if (!/(?:sdk\.events|EventSource|\bsubscribe\b)/.test(ceUi.combined)) failures.push('F5.3a: agistack.cloud-edge/ui Remote Tasks missing live SSE/event subscription');
  if (!/\/tasks\/[^'"`\n]*cancel|cancelTask|handleCancel/i.test(ceUi.combined)) failures.push('F5.3a: agistack.cloud-edge/ui Remote Tasks missing task cancel action');
  if (!/waiting_approval|WaitingApproval|approveTask|resolveApproval|\/approve\b/i.test(ceUi.combined)) failures.push('F5.3a: agistack.cloud-edge/ui Remote Tasks missing remote approval handling');

  // F5.3b: cloud-edge & cloud-sandbox DTO parity, login, allow_remote_dispatch, ExecutionTargetSelector
  if (!cePkg.includes('@agistack/cloud-edge-contracts') || !/@agistack\/cloud-edge-contracts\/generated\//.test(ceUi.combined)) {
    failures.push('F5.3b: agistack.cloud-edge/ui must import generated DTOs from @agistack/cloud-edge-contracts/generated/*');
  }
  for (const dup of ['ExecutionTarget', 'UserDevice', 'DispatchedTask', 'CloudStatus']) {
    if (new RegExp(`\\b(?:export\\s+)?(?:interface|type)\\s+${dup}\\b`).test(ceUi.combined)) failures.push(`F5.3b: agistack.cloud-edge/ui hand-duplicates DTO '${dup}'`);
  }
  const hasEmailLogin = (/\bsetEmail\b|type\s*=\s*['"]email['"]|\bemail\s*:/.test(ceUi.combined)) && (/\bsetPassword\b|\bpassword\s*:/.test(ceUi.combined));
  if (!hasEmailLogin) failures.push('F5.3b: CloudEdgeSettingsView must expose email+password account login');
  const hasDispatchToggle = /\b(?:setAllowRemoteDispatch|allowRemoteDispatch)\b/.test(ceUi.combined)
    || /type\s*=\s*['"]checkbox['"][\s\S]{0,240}allow_remote_dispatch|allow_remote_dispatch[\s\S]{0,240}(?:onChange|onClick)/.test(ceUi.combined);
  if (!hasDispatchToggle) failures.push('F5.3b: CloudEdgeSettingsView must expose interactive allow_remote_dispatch toggle');
  const targetSelBody = extractNamedFunctionBody(ceUi.combined, 'ExecutionTargetSelector');
  if (!targetSelBody) {
    failures.push('F5.3b: ExecutionTargetSelector not found in agistack.cloud-edge/ui');
  } else {
    if (/if\s*\(\s*!effectiveSessionId\s*\)\s*return\s*;/.test(targetSelBody) || !/(?:localStorage|sessionStorage|draftTarget|pendingTarget|defaultTarget|panelState|sdk\.storage)/.test(targetSelBody)) {
      failures.push('F5.3b: ExecutionTargetSelector must persist draft target before session creation');
    }
    if (!hasCatchBlockMatching(targetSelBody, /\bsetTarget\s*\(/) || !/(?:Toast|onNotify|sdk\.notify|setError|role\s*=\s*['"]alert['"]|StatusBanner)/.test(targetSelBody)) {
      failures.push('F5.3b: ExecutionTargetSelector must rollback target and surface error feedback on failure');
    }
  }

  const csPkg = readFileOrEmpty(path.join(repoRoot, 'plugins/agistack.cloud-sandbox/ui/package.json'));
  const csUi = readDirStripped(path.join(repoRoot, 'plugins/agistack.cloud-sandbox/ui/src'));
  if (!csPkg.includes('@agistack/cloud-sandbox-contracts') || !/@agistack\/cloud-sandbox-contracts\/generated\//.test(csUi.combined)) {
    failures.push('F5.3b: agistack.cloud-sandbox/ui must import generated DTOs from @agistack/cloud-sandbox-contracts/generated/*');
  }
  for (const dup of ['SandboxCapabilities', 'ProviderSummary', 'SandboxStatus', 'SandboxInstance', 'TestResult']) {
    if (new RegExp(`\\b(?:export\\s+)?(?:interface|type)\\s+${dup}\\b`).test(csUi.combined)) failures.push(`F5.3b: agistack.cloud-sandbox/ui hand-duplicates DTO '${dup}'`);
  }
  if (!/effective_provider/.test(csUi.combined) || !/fallback_provider/.test(csUi.combined) || !/degraded/.test(csUi.combined)) {
    failures.push('F5.3b: agistack.cloud-sandbox/ui must render effective_provider, fallback_provider, and degraded status');
  }
  for (const pid of ['agistack.tools-workspace', 'agistack.lsp']) {
    const toml = readTomlStripped(path.join(repoRoot, 'plugins', pid, 'agistack-plugin.toml'));
    if (!/placement\s*=\s*['"]settings['"]/.test(toml) || !/category\s*=\s*['"]workspace['"]/.test(toml)) failures.push(`F5.3b: plugins/${pid}/agistack-plugin.toml must set placement = "settings" and category = "workspace"`);
  }

  // F5.3c: agistack.browser/ui & agistack.cua settings + live preview kill switch
  const browserUiDir = path.join(repoRoot, 'plugins/agistack.browser/ui');
  const browserToml = readTomlStripped(path.join(repoRoot, 'plugins/agistack.browser/agistack-plugin.toml'));
  if (!fs.existsSync(path.join(browserUiDir, 'src/BrowserLiveTab.tsx'))) failures.push('F5.3c: plugins/agistack.browser/ui/src/BrowserLiveTab.tsx missing');
  else if (!/(stop|take\s*over|kill|takeover)/i.test(readDirStripped(path.join(browserUiDir, 'src')).combined)) failures.push('F5.3c: BrowserLiveTab.tsx missing Stop / Take Over kill switch');
  if (!/rightbar\.tab\.body/.test(browserToml)) failures.push('F5.3c: plugins/agistack.browser/agistack-plugin.toml must register rightbar.tab.body live preview slot');
  const cuaToml = readTomlStripped(path.join(repoRoot, 'plugins/agistack.cua/agistack-plugin.toml'));
  const cuaUi = readDirStripped(path.join(repoRoot, 'plugins/agistack.cua/ui/src'));
  if (!/placement\s*=\s*['"]settings['"]/.test(cuaToml) || !/rightbar\.tab\.body/.test(cuaToml)) failures.push('F5.3c: plugins/agistack.cua/agistack-plugin.toml must place permissions in settings and register rightbar.tab.body');
  if (!/(stop|take\s*over|kill|takeover)/i.test(cuaUi.combined)) failures.push('F5.3c: agistack.cua/ui missing Stop / Take Over kill switch');

  // F5.3d: handleUpdateAll -> PluginInstallReview, ConfirmDialog across 5 surfaces, onboarding, MemoryGraph
  const pluginsPanel = stripJsComments(readFileOrEmpty(path.join(repoRoot, 'apps/web/src/components/PluginsPanel.tsx')));
  const pluginInstalledTab = stripJsComments(readFileOrEmpty(path.join(repoRoot, 'apps/web/src/components/PluginInstalledTab.tsx')));
  const updBody = extractNamedFunctionBody(pluginsPanel, 'handleUpdateAll');
  const reviewRefRe = /(?:inspectPlugin|handleInspect|handleReviewUpdate|setPendingUpdate|setPendingUpdates|setBatchReview|reviewQueue|PluginInstallReview)/;
  if (!updBody || !reviewRefRe.test(updBody) || /\bapplyPluginUpdates\s*\(/.test(updBody)) failures.push('F5.3d: PluginsPanel.tsx handleUpdateAll must route updates through PluginInstallReview');
  const delivUi = readDirStripped(path.join(repoRoot, 'plugins/agistack.deliverables/ui/src'));
  const memUi = readDirStripped(path.join(repoRoot, 'plugins/agistack.memory-graph/ui/src'));
  const confirmSurfaces = [
    ['PluginsPanel/PluginInstalledTab', `${pluginsPanel}\n${pluginInstalledTab}`],
    ['agistack.deliverables/ui', delivUi.combined],
    ['agistack.memory-graph/ui', memUi.combined],
    ['agistack.cloud-edge/ui', ceUi.combined],
    ['agistack.cloud-sandbox/ui', csUi.combined],
  ];
  for (const [label, src] of confirmSurfaces) {
    if (!/<ConfirmDialog\b/.test(src)) failures.push(`F5.3d: ${label} must wire <ConfirmDialog> for destructive actions`);
  }
  const webAll = readDirStripped(path.join(repoRoot, 'apps/web/src')).combined;
  if (!/(OnboardingChecklist|onboarding.*checklist|setup.*checklist)/i.test(webAll)) failures.push('F5.3d: apps/web/src missing 3-step first-run onboarding checklist');
  if (/project_id\s*:\s*['"]default['"]|encodeURIComponent\s*\(\s*['"]default['"]\s*\)/.test(memUi.combined)) failures.push("F5.3d: agistack.memory-graph/ui still hardcodes project_id 'default'");
  if (!/(nodeById|nodeMap|nodesById|nameById|nodes\.find)/i.test(memUi.combined)) failures.push('F5.3d: agistack.memory-graph/ui must resolve source_uuid/target_uuid to readable node names');

  // F5.4a: @agistack/ui-primitives 10 exports + ZERO window.confirm()
  const primIdx = stripJsComments(readFileOrEmpty(path.join(repoRoot, 'packages/ui-primitives/src/index.ts')));
  for (const prim of ['Button', 'Panel', 'ConfirmDialog', 'Card', 'Badge', 'Tabs', 'Select', 'EmptyState', 'StatusBanner', 'Toast']) {
    if (!new RegExp(`\\b${prim}\\b`).test(primIdx)) failures.push(`F5.4a: packages/ui-primitives/src/index.ts missing export '${prim}'`);
  }
  const windowConfirmHits = [];
  for (const rootRel of ['apps', 'packages', 'plugins']) {
    const rootDir = path.join(repoRoot, rootRel);
    const files = walkFiles(rootDir, (p) => {
      const rel = path.relative(rootDir, p).replace(/\\/g, '/');
      return /\.(ts|tsx|js|jsx)$/.test(rel) && !/\.(test|spec)\./.test(rel) && !/(?:^|\/)dist\//.test(rel);
    });
    for (const file of files) {
      if (/\bwindow\.confirm\s*\(/.test(stripJsComments(fs.readFileSync(file, 'utf8')))) windowConfirmHits.push(path.relative(repoRoot, file));
    }
  }
  if (windowConfirmHits.length > 0) failures.push(`F5.4a: found forbidden window.confirm() in: ${windowConfirmHits.join(', ')}`);

  // F5.4b: SettingsModal.tsx non-empty guard + balanced top-level effect dep-array parsing
  const settingsModal = stripJsComments(readFileOrEmpty(path.join(repoRoot, 'apps/web/src/host/SettingsModal.tsx')));
  if (!settingsModal) {
    failures.push('F5.4b: apps/web/src/host/SettingsModal.tsx missing or empty');
  } else {
    let effectCount = 0;
    for (const em of settingsModal.matchAll(/\buse(?:Layout)?Effect\s*\(/g)) {
      effectCount += 1;
      const openParen = em.index + em[0].length - 1;
      const closeParen = findMatchingDelimiter(settingsModal, openParen, '(', ')');
      if (closeParen > openParen) {
        const args = splitTopLevelArgs(settingsModal.slice(openParen + 1, closeParen).trim());
        if (args.length < 2 || !args[1].startsWith('[') || !args[1].endsWith(']')) {
          failures.push('F5.4b: SettingsModal.tsx has useLayoutEffect/useEffect without explicit dependency array');
        }
      }
    }
    if (effectCount === 0) {
      failures.push('F5.4b: SettingsModal.tsx contains no useEffect/useLayoutEffect hooks');
    }
  }

  // F5.4e: Lazy-load inactive/viewOnly adapters in composition.ts
  const compSrc = stripJsComments(readFileOrEmpty(path.join(repoRoot, 'apps/web/src/plugins/packages/composition.ts')));
  const eagerViewOnlyMatches = compSrc.match(/useEntry\s*\([^)]*viewOnly\s*:\s*true/g) || [];
  if (eagerViewOnlyMatches.length >= 4 && !/activeView|enabled\s*:|shouldLoad|lazy/i.test(compSrc)) {
    failures.push('F5.4e: composition.ts still eagerly leases all viewOnly plugin adapters on initial boot');
  }
  return { ok: failures.length === 0, failures, windowConfirmHits };
}

export async function evaluateLayoutColumnsContract(repoRoot) {
  const columnsPath = path.join(repoRoot, 'apps/web/src/host/layout/columns.ts');
  const mod = await import(`${pathToFileURL(columnsPath).href}?t=${Date.now()}`);
  const base = { leftOpen: true, leftPreferredWidth: 260, rightOpen: true, rightFullscreen: false };
  return {
    SIDEBAR_AUTO_COLLAPSE: mod.SIDEBAR_AUTO_COLLAPSE,
    SIDEBAR_DRAWER_BREAKPOINT: mod.SIDEBAR_DRAWER_BREAKPOINT,
    CENTER_MIN: mod.CENTER_MIN,
    RIGHTBAR_MIN: mod.RIGHTBAR_MIN,
    wide: mod.computeLayoutColumns({ ...base, viewportWidth: 1440, rightPreferredWidth: 500 }),
    mid: mod.computeLayoutColumns({ ...base, viewportWidth: 1100, rightPreferredWidth: 420 }),
    autoCollapse: mod.computeLayoutColumns({ ...base, viewportWidth: 900, rightPreferredWidth: 400 }),
    narrow: mod.computeLayoutColumns({ ...base, viewportWidth: 700, rightPreferredWidth: 420 }),
  };
}
