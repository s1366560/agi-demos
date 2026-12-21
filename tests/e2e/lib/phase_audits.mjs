// Reusable opaque-box static, manifest, Electron, transport-resilience, and
// Phase 1-4 architectural contract audits. Zero external dependencies.
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import {
  collectCalleeClosure,
  extractCallableBody,
  extractClassBody,
  extractNamedCallable,
  extractNamedFunctionBody,
  readDirStripped,
  readFileOrEmpty,
  readRustNonTestDir,
  readRustNonTestFile,
  skipQuotedString,
  splitTopLevelArgs,
  stripRustComments,
} from './phase_parse.mjs';
import { findMatchingDelimiter, stripTomlComment } from './source_parsers.mjs';
import { auditDesktopElectron, auditDocsAndSymlinks, stripJsComments, walkFiles } from './static_audit.mjs';

export {
  collectCalleeClosure,
  extractCallableBody,
  extractClassBody,
  extractNamedCallable,
  extractNamedFunctionBody,
  readDirStripped,
  readFileOrEmpty,
  readRustNonTestDir,
  readRustNonTestFile,
  skipQuotedString,
  splitTopLevelArgs,
  stripRustComments,
};

const EMOJI_RE = /\p{Emoji_Presentation}/u;
const F4_EXEMPT_CATALOG_FILES = new Set(['market_packs.rs', 'builtin_catalog.rs']);

export function auditUnifiedSpecDecision1(repoRoot) {
  const failures = [];
  let docAudit = null;
  try { docAudit = auditDocsAndSymlinks(repoRoot); }
  catch (err) { failures.push(`auditDocsAndSymlinks failed: ${err instanceof Error ? err.message : String(err)}`); }
  for (const sym of docAudit?.symlinks ?? []) {
    if (!sym.isSymlink || sym.target !== sym.expectedTarget || !sym.resolvedExists) {
      failures.push(`Broken doc symlink ${sym.link}: expected -> ${sym.expectedTarget}, got ${sym.target}`);
    }
  }
  if (docAudit?.productForbidden.length) failures.push(`PRODUCT.md contains forbidden legacy terms: ${docAudit.productForbidden.join(', ')}`);
  if (docAudit?.productRequiredMissing.length) failures.push(`PRODUCT.md missing required terms: ${docAudit.productRequiredMissing.join(', ')}`);
  if (docAudit?.agentsForbidden.length) failures.push(`AGENTS.md contains forbidden terms: ${docAudit.agentsForbidden.join(', ')}`);
  if (docAudit?.agentsRequiredMissing.length) failures.push(`AGENTS.md missing required terms: ${docAudit.agentsRequiredMissing.join(', ')}`);

  const designText = readFileOrEmpty(path.join(repoRoot, 'DESIGN.md'));
  const productText = readFileOrEmpty(path.join(repoRoot, 'PRODUCT.md'));
  const agentsText = readFileOrEmpty(path.join(repoRoot, 'AGENTS.md'));
  const tokensText = readFileOrEmpty(path.join(repoRoot, 'apps/web/src/styles/tokens.css'));
  if (!designText) failures.push('DESIGN.md missing or empty');
  if (!productText) failures.push('PRODUCT.md missing or empty');
  if (!tokensText) failures.push('apps/web/src/styles/tokens.css missing or empty');

  for (const hex of ['#171717', '#212121', '#f7f7f8', '#ffffff']) {
    const re = new RegExp(hex, 'i');
    if (!re.test(designText)) failures.push(`DESIGN.md missing Quiet Studio v2 token ${hex}`);
    if (!re.test(tokensText)) failures.push(`tokens.css missing Quiet Studio v2 token ${hex}`);
  }
  if (!/data-theme\s*=\s*['"]dark['"]/i.test(tokensText) || !/data-theme\s*=\s*['"]light['"]/i.test(tokensText)) failures.push('tokens.css must define both dark and light data-theme blocks');
  if (!/Light\s*\|\s*Dark\s*\|\s*System/i.test(designText) && !(/light/i.test(designText) && /dark/i.test(designText) && /system/i.test(designText))) failures.push('DESIGN.md must document Light | Dark | System themes');
  if (!/DESIGN\.md/.test(productText) || !/Quiet Studio/i.test(productText)) failures.push('PRODUCT.md must explicitly align visual layer with DESIGN.md Quiet Studio v2');
  if (!/light/i.test(productText) || !/dark/i.test(productText) || !/system/i.test(productText)) failures.push('PRODUCT.md must document Light | Dark | System dual themes');
  for (const hex of ['#080C12', '#0F141D', '#151A24', '#242B36', '#38D6FF', '#35D399', '#F0B35A', '#FF6978']) {
    const re = new RegExp(hex, 'i');
    if (re.test(productText)) failures.push(`PRODUCT.md still contains conflicting navy/cyan token ${hex}`);
    if (re.test(designText)) failures.push(`DESIGN.md contains forbidden navy/cyan token ${hex}`);
  }
  for (const ref of ['design-prototype/agistack-desktop-agent-mission-control', 'docs/product/desktop-agent-ui/', 'ralph-progress.json']) {
    if (productText.includes(ref)) failures.push(`PRODUCT.md still contains dead reference: ${ref}`);
    if (designText.includes(ref)) failures.push(`DESIGN.md contains dead reference: ${ref}`);
  }
  const combinedDocs = `${designText}\n${productText}`;
  for (const group of ['Work', 'Automations', 'Environment', 'Insights']) {
    if (!new RegExp(`\\b${group}\\b`).test(combinedDocs)) failures.push(`Unified spec missing primary navigation group: ${group}`);
  }
  if (!/Attention/i.test(combinedDocs)) failures.push('Unified spec missing Global Attention Queue');
  if (!/(status\s*(header\s*)?bar|persistent.*header|常驻.*状态|header\s*bar)/i.test(combinedDocs)) failures.push('Unified spec missing persistent status bar specification');
  if (!/(HITL|composer.*takeover|seat\s*takeover|审批.*接管|输入框接管)/i.test(combinedDocs)) failures.push('Unified spec missing HITL composer takeover specification');
  for (const [label, text] of [['DESIGN.md', designText], ['PRODUCT.md', productText], ['AGENTS.md', agentsText]]) {
    if (EMOJI_RE.test(text)) failures.push(`${label} contains literal emoji characters`);
  }
  return { ok: failures.length === 0, failures, docAudit };
}


export function auditElectronDecision3AndLifecycle(repoRoot) {
  const failures = [];
  const electronAudit = auditDesktopElectron(repoRoot);
  const electronDir = readDirStripped(path.join(repoRoot, 'apps/desktop/electron'), (p) => p.endsWith('.ts'));
  const filterSrc = (exclude) => Object.entries(electronDir.byFile).filter(([f]) => !exclude.includes(path.basename(f))).map(([, v]) => v.stripped).join('\n');
  const nonShellSrc = filterSrc(['loginShellEnv.ts']);
  const themeEligibleSrc = filterSrc(['loginShellEnv.ts', 'recoveryStore.ts', 'hostRecovery.ts']);

  if (electronAudit.handlersWithoutTrustedSender.length > 0) failures.push(`Electron ipcMain handlers missing assertTrustedSender: ${electronAudit.handlersWithoutTrustedSender.join(', ')}`);
  if (electronAudit.preloadExposesRawIpcRenderer) failures.push('Electron preload.ts exposes raw ipcRenderer');
  for (const flag of [/contextIsolation\s*:\s*true/, /nodeIntegration\s*:\s*false/, /sandbox\s*:\s*true/]) {
    if (!flag.test(nonShellSrc)) failures.push(`Electron BrowserWindow missing security preference ${flag}`);
  }
  if (/AGISTACK_IPC_SECRET|X-AgiStack-IPC-Secret/i.test(electronAudit.preloadStripped)) failures.push('Electron preload.ts references IPC secret');
  if (!/['"`]--profile(?:['"`]\s*,\s*['"`]|=)desktop['"`]/.test(nonShellSrc)) failures.push('Electron must spawn agistack-host strictly with --profile desktop');
  if (/['"`]--profile(?:['"`]\s*,\s*['"`]|=)cloud['"`]/.test(nonShellSrc)) failures.push('Electron violates Decision #3 by spawning --profile cloud');
  if (!/['"]127\.0\.0\.1:0['"]/.test(nonShellSrc)) failures.push('Electron must bind agistack-host to 127.0.0.1:0');

  const forbiddenCloudSwitchRe =
    /\b(?:set-?cloud-?host|switch-?host-?mode|connect-?(?:remote-?host|cloud)|set-?remote-?host|remote-?cloud-?mode|direct-?cloud-?(?:mode|host)?|use-?cloud-?host)\b/i;
  const forbiddenChannelRe = /^desktop:.*(?:cloud-?host|remote-?host|connect-?cloud|host-?mode)/i;
  for (const ch of electronAudit.ipcHandlerChannels) {
    if (forbiddenCloudSwitchRe.test(ch) || forbiddenChannelRe.test(ch)) failures.push(`Electron IPC channel violates Decision #3 single-mode boundary: ${ch}`);
  }
  if (forbiddenCloudSwitchRe.test(nonShellSrc)) failures.push('Electron source violates Decision #3 by adding direct-cloud host takeover mode');
  if (!/http:\/\/127\.0\.0\.1:\$\{/.test(nonShellSrc) || !/ws:\/\/127\.0\.0\.1:\$\{/.test(nonShellSrc)) failures.push('Electron webRequest secret injection must remain strictly scoped to 127.0.0.1');
  if (/['"`](?:<all_urls>|(?:https?|wss?|\*):\/\/(?!127\.0\.0\.1[:/])[^'"`*]*\*[^'"`]*)['"`]/.test(nonShellSrc)) {
    failures.push('Electron webRequest URL filter must NOT include non-loopback wildcard URLs');
  }

  const spawnCalls = [];
  for (const m of nonShellSrc.matchAll(/\bspawn\s*\(/g)) {
    const openParen = m.index + m[0].length - 1;
    const closeParen = findMatchingDelimiter(nonShellSrc, openParen, '(', ')');
    if (closeParen > openParen) spawnCalls.push(nonShellSrc.slice(openParen + 1, closeParen));
  }
  if (spawnCalls.length === 0 || !spawnCalls.some((s) => /stdio\s*:\s*\[\s*['"]pipe['"]\s*,\s*['"]pipe['"]\s*,\s*['"]pipe['"]\s*\]/.test(s))) failures.push("Electron host spawn must use stdio: ['pipe', 'pipe', 'pipe'] for parent-death EOF watchdog");
  if (spawnCalls.some((s) => /stdio\s*:\s*\[\s*['"]ignore['"]/.test(s))) failures.push("Electron host spawn still uses stdio: ['ignore', ...] instead of piping stdin");
  const mainSrc = Object.entries(electronDir.byFile).find(([f]) => path.basename(f) === 'main.ts')?.[1]?.stripped ?? '';
  const bareProc = '(?<![A-Za-z0-9_$])(?<!\\.\\s*)(?:globalThis\\s*\\.\\s*)?process\\s*\\.\\s*(?:on|once)\\s*\\(\\s*';
  const procSigIntRe = new RegExp(`${bareProc}['"]SIGINT['"]`);
  const procSigTermRe = new RegExp(`${bareProc}['"]SIGTERM['"]`);
  let mainTopSrc = mainSrc;
  for (const fm of [...mainSrc.matchAll(/(?:^|[\n;{}])[ \t\r]*(?:export\s+(?:default\s+)?)?(?:async\s+)?function\s+[A-Za-z_$][A-Za-z0-9_$]*(?:<[^>]+>)?\s*\(/g)].reverse()) {
    const op = fm.index + fm[0].length - 1;
    const body = extractCallableBody(mainTopSrc, op, true);
    const start = body ? mainTopSrc.indexOf(body, op) : -1;
    if (start >= 0) {
      const blankFrom = fm.index + (/^[\n;{}]/.test(fm[0]) ? 1 : 0);
      const blankEnd = start + body.length + (mainTopSrc[start + body.length] === '}' ? 1 : 0);
      mainTopSrc = mainTopSrc.slice(0, blankFrom) + ' '.repeat(blankEnd - blankFrom) + mainTopSrc.slice(blankEnd);
    }
  }
  const procExprRe = /^(?:globalThis\s*\.\s*)?process(?:\s+as(?![\s\S]*(?:&&|\|\||\?\?))\s+[A-Za-z_$][A-Za-z0-9_$.<>,\s|&'"():;{}[\]]*)?$/;
  const objProcPropRe = /^(?:process|[A-Za-z_$][A-Za-z0-9_$]*\s*:\s*(?:globalThis\s*\.\s*)?process)(?:\s+as(?![\s\S]*(?:&&|\|\||\?\?))\s+[A-Za-z_$][A-Za-z0-9_$.<>,\s|&'"():;{}[\]]*)?$/;
  const hasBalancedAngles = (s) => {
    let depth = 0;
    for (let i = 0; i < s.length; i += 1) {
      const c = s[i];
      if (c === "'" || c === '"' || c === '`') { i = skipQuotedString(s, i) - 1; continue; }
      if (c === '=' && s[i + 1] === '>') { i += 1; continue; }
      if (c === '<') depth += 1;
      else if (c === '>') { if (depth === 0) return false; depth -= 1; }
    }
    return depth === 0;
  };
  const isProcessExpr = (raw) => {
    const t = raw.trim();
    if (procExprRe.test(t) && hasBalancedAngles(t)) return true;
    return t.startsWith('{') && t.endsWith('}') && splitTopLevelArgs(t.slice(1, -1), 'call').some((p) => { const pt = p.trim(); return objProcPropRe.test(pt) && hasBalancedAngles(pt); });
  };
  const splitParamDefault = (param) => {
    let depth = 0, angle = 0;
    for (let i = 0; i < param.length; i += 1) {
      const c = param[i];
      if (c === "'" || c === '"' || c === '`') { i = skipQuotedString(param, i) - 1; continue; }
      if ('([{'.includes(c)) depth += 1;
      else if (')]}'.includes(c)) depth = Math.max(0, depth - 1);
      else if (c === '=' && param[i + 1] === '>') { i += 1; continue; }
      else if (c === '<') angle += 1;
      else if (c === '>' && angle > 0) angle -= 1;
      else if (c === '=' && depth === 0 && angle === 0 && !'=>='.includes(param[i + 1] ?? '') && !'!='.includes(param[i - 1] ?? '')) {
        return { lhs: param.slice(0, i).trim(), rhs: param.slice(i + 1).trim() };
      }
    }
    return { lhs: param.trim(), rhs: null };
  };
  const hasDestrProc = (s) => {
    const cb = findMatchingDelimiter(s, 0, '{', '}');
    return cb > 0 && splitTopLevelArgs(s.slice(1, cb), 'type').some((k) => /^(?:process(?:\s*=|$)|[A-Za-z_$][A-Za-z0-9_$]*\s*:\s*process(?:\s*=|$))/.test(k.trim()));
  };
  const hasLocalProcShadow = (src) => {
    for (let i = 0; i < src.length; i += 1) {
      if (src[i] === "'" || src[i] === '"' || src[i] === '`') { i = skipQuotedString(src, i) - 1; continue; }
      if (!/[clv]/.test(src[i]) || (i > 0 && /[A-Za-z0-9_$]/.test(src[i - 1]))) continue;
      const kw = /^(?:const|let|var)\s+/.exec(src.slice(i, i + 16));
      if (!kw) continue;
      let j = i + kw[0].length;
      while (j < src.length && /\s/.test(src[j])) j += 1;
      if (/^process\b/.test(src.slice(j, j + 12))) return true;
      if (src[j] === '{') {
        const cb = findMatchingDelimiter(src, j, '{', '}');
        if (cb < 0) return false;
        if (hasDestrProc(src.slice(j, cb + 1))) return true;
        i = cb;
      }
    }
    return false;
  };
  const reachableMainSrc = collectCalleeClosure(mainTopSrc, mainSrc, 3);
  let hasSignalCleanup = procSigIntRe.test(mainTopSrc) && procSigTermRe.test(mainTopSrc);
  for (const m of hasSignalCleanup ? [] : nonShellSrc.matchAll(/\bfunction\s+([A-Za-z_$][A-Za-z0-9_$]*)(?:<[^>]+>)?\s*\(/g)) {
    const op = m.index + m[0].length - 1;
    const cp = findMatchingDelimiter(nonShellSrc, op, '(', ')');
    const body = cp > op ? extractCallableBody(nonShellSrc, op, true) : null;
    if (!body || !/\.\s*(?:on|once)\s*\(\s*['"]SIGINT['"]/.test(body) || !/\.\s*(?:on|once)\s*\(\s*['"]SIGTERM['"]/.test(body)) continue;
    const callRe = new RegExp(`\\b${m[1].replace(/\$/g, '\\$')}\\s*\\(`, 'g');
    const calls = [...reachableMainSrc.matchAll(callRe)].filter((c) => !/(?<![A-Za-z0-9_$.])function(?:\s*\*\s*|\s+)$/.test(reachableMainSrc.slice(Math.max(0, c.index - 32), c.index)));
    if (calls.length === 0) continue;
    const params = splitTopLevelArgs(nonShellSrc.slice(op + 1, cp), 'type');
    const shadowsProcess = params.some((p) => { const lhs = splitParamDefault(p).lhs; return lhs.startsWith('{') ? hasDestrProc(lhs) : lhs.split(':')[0].trim().replace(/\?$/, '') === 'process'; }) || hasLocalProcShadow(body);
    const bodyUsesDirectProcess = !shadowsProcess && procSigIntRe.test(body) && procSigTermRe.test(body);
    const defaultProcIdxs = params.map((p, idx) => {
      const { lhs, rhs } = splitParamDefault(p);
      if (lhs.startsWith('{')) {
        const cb = findMatchingDelimiter(lhs, 0, '{', '}');
        const hit = cb > 0 && splitTopLevelArgs(lhs.slice(1, cb), 'type').find((k) => { const d = splitParamDefault(k); return d.rhs && isProcessExpr(d.rhs); });
        if (hit) return { idx, key: hit.split(/[=:]/)[0].trim() };
      }
      return rhs && isProcessExpr(rhs) ? { idx, key: null } : null;
    }).filter(Boolean);
    const usesProcess = bodyUsesDirectProcess || calls.some((c) => {
      const p = c.index + c[0].length - 1;
      const e = findMatchingDelimiter(reachableMainSrc, p, '(', ')');
      if (e <= p) return false;
      const args = splitTopLevelArgs(reachableMainSrc.slice(p + 1, e), 'call');
      if (args.some(isProcessExpr)) return true;
      return defaultProcIdxs.some(({ idx, key }) => {
        if (idx >= args.length || args[idx].trim() === 'undefined') return true;
        const passed = args[idx].trim();
        if (key && passed.startsWith('{') && passed.endsWith('}')) {
          const keyRe = new RegExp(`^${key.replace(/\$/g, '\\$')}(?:\\s*:|$)`);
          return !splitTopLevelArgs(passed.slice(1, -1), 'call').some((pr) => keyRe.test(pr.trim()) && !/:\s*undefined\s*$/.test(pr.trim()));
        }
        return false;
      });
    });
    if (usesProcess) { hasSignalCleanup = true; break; }
  }
  if (!hasSignalCleanup) failures.push('Electron must register both SIGINT and SIGTERM handlers for host cleanup');
  if (/\bchild\.stderr\?\.\s*resume\s*\(\s*\)/.test(nonShellSrc)) failures.push('Electron must not discard host stderr via bare child.stderr?.resume()');
  if (!/\.stderr\?\.\s*on\s*\(\s*['"]data['"]/.test(nonShellSrc) && !/\.stderr\.on\s*\(\s*['"]data['"]/.test(nonShellSrc)) failures.push('Electron must attach a bounded redacted stderr data handler');

  if (/backgroundColor\s*:\s*['"]#212121['"]\s*[,\n}]/.test(themeEligibleSrc)) failures.push("Electron BrowserWindow still hardcodes backgroundColor: '#212121'");
  if (!/#ffffff/i.test(themeEligibleSrc) || !/#212121/i.test(themeEligibleSrc) || !/nativeTheme/.test(themeEligibleSrc)) failures.push('Electron must resolve dynamic #ffffff/#212121 BrowserWindow backgroundColor via nativeTheme');
  const themeHandleMatch = /ipcMain\.handle\s*\(\s*['"]desktop:set-theme-source['"]/.exec(themeEligibleSrc);
  if (!themeHandleMatch) {
    failures.push('Electron missing desktop:set-theme-source IPC handler');
  } else {
    const openParen = themeEligibleSrc.indexOf('(', themeHandleMatch.index);
    const closeParen = findMatchingDelimiter(themeEligibleSrc, openParen, '(', ')');
    const handlerSlice = closeParen > openParen ? themeEligibleSrc.slice(openParen + 1, closeParen) : '';
    if (!/\b(?:writeFileSync|writeFile|writeAtomic)\b/.test(collectCalleeClosure(handlerSlice, themeEligibleSrc, 3))) {
      failures.push('Electron desktop:set-theme-source must persist theme preference to disk');
    }
  }
  if (!/\b(?:readFileSync|readFile)\b/.test(themeEligibleSrc)) failures.push('Electron must load persisted theme preference from disk before BrowserWindow paint');

  const indexHtml = readFileOrEmpty(path.join(repoRoot, 'apps/web/index.html'));
  if (!indexHtml) failures.push('apps/web/index.html missing');
  else {
    if (/\|\|\s*['"]dark['"]/.test(indexHtml)) failures.push("apps/web/index.html still forces fallback || 'dark' instead of honoring system theme");
    if (!/#ffffff/i.test(indexHtml) || !/#212121/i.test(indexHtml)) failures.push('apps/web/index.html pre-paint script must set #212121 (dark) / #ffffff (light)');
  }
  return { ok: failures.length === 0, failures, electronAudit };
}

function findClassAcrossFiles(byFile, className) {
  for (const { stripped } of Object.values(byFile)) {
    const body = extractClassBody(stripped, className);
    if (body !== null) return body;
  }
  return null;
}

function hasEventListenerFor(src, eventRe, targetRe, helperSrc = src) {
  for (const m of src.matchAll(/\baddEventListener\s*\(/g)) {
    const cp = findMatchingDelimiter(src, m.index + m[0].length - 1, '(', ')');
    if (cp < 0) continue;
    const args = splitTopLevelArgs(src.slice(m.index + m[0].length, cp), 'call');
    if (args.length < 2 || !eventRe.test(args[0])) continue;
    if (targetRe.test(args[1])) return true;
    const idm = /^([A-Za-z_$][A-Za-z0-9_$]*)$/.exec(args[1].trim());
    const seed = idm ? extractNamedFunctionBody(helperSrc, idm[1]) : args[1];
    if (seed && targetRe.test(collectCalleeClosure(seed, helperSrc, 1))) return true;
  }
  return false;
}

function hasBoundHelperListener(callSrc, modSrc, eventRe, argRe) {
  for (const m of callSrc.matchAll(/\b([A-Za-z_$][A-Za-z0-9_$]*)\s*\(/g)) {
    if (/(?<![A-Za-z0-9_$.])function(?:\s*\*\s*|\s+)$/.test(callSrc.slice(Math.max(0, m.index - 32), m.index))) continue;
    const cp = findMatchingDelimiter(callSrc, m.index + m[0].length - 1, '(', ')');
    const idx = cp > 0 ? splitTopLevelArgs(callSrc.slice(m.index + m[0].length, cp), 'call').findIndex((a) => argRe.test(a)) : -1;
    const fn = idx >= 0 ? extractNamedCallable(modSrc, m[1]) : null;
    if (!fn) continue;
    const pRaw = splitTopLevelArgs(fn.paramsRaw, 'type')[idx] ?? null;
    const pName = pRaw?.replace(/^[\s{.]+/, '').match(/^[A-Za-z_$][A-Za-z0-9_$]*/)?.[0];
    if (hasEventListenerFor(fn.body, eventRe, pName ? new RegExp(`\\b${pName.replace(/\$/g, '\\$')}\\b`) : argRe, modSrc)) return true;
  }
  return false;
}

function hasJitterInClassOrHelper(classBody, nonRecoverySrc) {
  if (!classBody) return false;
  if (/Math\.random\s*\(/.test(classBody)) return true;
  for (const m of classBody.matchAll(/\b([A-Za-z_$][A-Za-z0-9_$]*(?:backoff|jitter|delay|reconnect)[A-Za-z0-9_$]*)\s*\(/gi)) {
    const fnBody = extractNamedFunctionBody(nonRecoverySrc, m[1]);
    if (fnBody && /Math\.random\s*\(/.test(fnBody)) return true;
  }
  return false;
}

export function auditFrontendResilience(repoRoot) {
  const failures = [];
  const services = readDirStripped(path.join(repoRoot, 'apps/web/src/services'));
  const host = readDirStripped(path.join(repoRoot, 'apps/web/src/host'));
  const nonRecoveryServices = Object.entries(services.byFile)
    .filter(([f]) => path.basename(f) !== 'readRecovery.ts')
    .map(([, v]) => v.stripped)
    .join('\n');

  const sseClass = findClassAcrossFiles(services.byFile, 'HostEventStreamClient');
  const wsClass = findClassAcrossFiles(services.byFile, 'AgiStackWsClient');
  const termWsClass = findClassAcrossFiles(services.byFile, 'AgiStackTerminalWsClient');

  if (/\bMAX_PRE_OPEN_FAILURES\b/.test(services.combined)) failures.push('F1.7a: hostEventStream still contains MAX_PRE_OPEN_FAILURES pre-open authHalted bug');
  if (/preOpenFailures\s*>=\s*(?:\d+|[A-Za-z_$][A-Za-z0-9_$]*)[\s\S]{0,160}authHalted\s*=\s*true/.test(services.combined)) {
    failures.push('F1.7a: hostEventStream still sets authHalted = true on pre-open EventSource.onerror');
  }
  if (!sseClass) {
    failures.push('F1.7a: HostEventStreamClient class not found under apps/web/src/services/');
  } else {
    const onErrMatch = /\.onerror\s*=\s*(?:async\s*)?\(/.exec(sseClass);
    if (onErrMatch) {
      const onErrBody = extractCallableBody(sseClass, onErrMatch.index + onErrMatch[0].length - 1);
      if (onErrBody && /authHalted\s*=\s*true/.test(onErrBody) && !/(?:isAuthStatusError|401|403|status\s*===?\s*40[13])/.test(onErrBody)) {
        failures.push('F1.7a: HostEventStreamClient es.onerror sets authHalted = true without verifying HTTP 401/403');
      }
    }
    if (!hasJitterInClassOrHelper(sseClass, nonRecoveryServices)) failures.push('F1.7a: HostEventStreamClient reconnect backoff must include Math.random() jitter');
    if (!/\.lastEventId\b/.test(sseClass) || !/(?:last_event_id|Last-Event-ID)/.test(sseClass)) {
      failures.push('F1.7a: HostEventStreamClient must capture ev.lastEventId and forward last_event_id on reconnect');
    }
  }
  const hasClassListeners = Boolean(sseClass && /['"]online['"]/.test(sseClass) && /agistack:identity-ok/.test(sseClass));
  const streamKey = Object.keys(services.byFile).find((f) => f.endsWith('hostEventStream.ts'));
  const streamSrc = streamKey ? services.byFile[streamKey].stripped : services.combined;
  const modSrc = sseClass ? streamSrc.replace(sseClass, '') : streamSrc;
  const subBody = extractNamedFunctionBody(modSrc, 'subscribePluginEvents');
  const hasHostEv = (e) => hasEventListenerFor(modSrc, e, /\bhostEventStream\b/) || hasBoundHelperListener(modSrc, modSrc, e, /\bhostEventStream\b/);
  const hasPluginEv = (e) => hasEventListenerFor(modSrc, e, /\bpluginStreams\b/) || hasBoundHelperListener(modSrc, modSrc, e, /\bpluginStreams\b/) || (subBody !== null && (hasEventListenerFor(subBody, e, /\b(?:pluginStreams|client|stream|entry)\b/, modSrc) || hasBoundHelperListener(subBody, modSrc, e, /\b(?:pluginStreams|client|stream|entry)\b/)));
  const hasHostL = hasClassListeners || (hasHostEv(/['"]online['"]/) && hasHostEv(/agistack:identity-ok/));
  if (sseClass && !hasHostL) failures.push('F1.7a: HostEventStreamClient / hostEventStream must subscribe to online and agistack:identity-ok');
  const hasPluginL = hasClassListeners || (hasPluginEv(/['"]online['"]/) && hasPluginEv(/agistack:identity-ok/));
  if (!streamSrc.includes('subscribePluginEvents')) failures.push('F1.7a: subscribePluginEvents not found in hostEventStream.ts');
  else if (!hasPluginL) failures.push('F1.7a: pluginStreams (subscribePluginEvents) must listen to both online and agistack:identity-ok');
  const recoveryKey = Object.keys(host.byFile).find((f) => f.endsWith('useAssemblyRecovery.ts'));
  const recoverySrc = recoveryKey ? host.byFile[recoveryKey].stripped : host.combined;
  if (!(hasClassListeners && /\bHostEventStreamClient\b/.test(recoverySrc)) && (!/['"]online['"]/.test(recoverySrc) || !/agistack:identity-ok/.test(recoverySrc))) {
    failures.push('F1.7a: useAssemblyRecovery must wire online and agistack:identity-ok recovery for /ui/stream');
  }

  if (!wsClass) failures.push('F1.7b: AgiStackWsClient not found under apps/web/src/services/');
  else {
    if (!hasJitterInClassOrHelper(wsClass, nonRecoveryServices)) failures.push('F1.7b: AgiStackWsClient reconnect backoff must include Math.random() jitter');
    if (!/(heartbeat|liveness|pingTimer|staleTimer|lastActivity|lastMessageAt)/i.test(wsClass)) {
      failures.push('F1.7b: AgiStackWsClient must implement heartbeat/liveness half-open detection');
    }
  }
  if (!termWsClass) failures.push('F1.7b: AgiStackTerminalWsClient not found under apps/web/src/services/');
  else {
    if (!/scheduleReconnect|reconnectTimer|reconnectAttempt/.test(termWsClass)) failures.push('F1.7b: AgiStackTerminalWsClient must implement automatic exponential backoff reconnect');
    if (!/['"]online['"]/.test(termWsClass) || !/agistack:identity-ok/.test(termWsClass)) failures.push('F1.7b: AgiStackTerminalWsClient must listen to online and agistack:identity-ok');
  }
  const termDockSrc = stripJsComments(readFileOrEmpty(path.join(repoRoot, 'plugins/agistack.dev-workspace/ui/src/rightbar/TerminalDockTab.tsx')));
  const termScreenSrc = stripJsComments(readFileOrEmpty(path.join(repoRoot, 'plugins/agistack.dev-workspace/ui/src/rightbar/TerminalScreen.tsx')));
  if (!/\breconnect/i.test(termDockSrc) && !/\breconnecting\b|terminal\.reconnecting/i.test(termScreenSrc)) {
    failures.push('F1.7b: TerminalDockTab.tsx / TerminalScreen.tsx must surface reconnecting status banner');
  }

  if (!/renew-batch/.test(host.combined) && !/renew-batch/.test(services.combined)) failures.push('F1.7c: frontend must call /ui/leases/renew-batch via LeaseCoordinator');
  if (!/LeaseCoordinator/.test(host.combined)) failures.push('F1.7c: shared LeaseCoordinator missing under apps/web/src/host/');
  const leaseKey = Object.keys(host.byFile).find((f) => f.endsWith('sessionLease.ts'));
  if (leaseKey) {
    const leaseSrc = host.byFile[leaseKey].stripped;
    const checkWakeOrder = (body) => {
      if (!body) return;
      const hideIdx = body.search(/\b(?:this\.)?hide\s*\(/);
      const renewIdx = body.search(/\b(?:this\.refresh|refresh|renew|renewBatch|coordinator)\b/);
      if (hideIdx !== -1 && (renewIdx === -1 || hideIdx < renewIdx)) {
        failures.push('F1.7c: sessionLease.ts wake handler must trigger batch renewal BEFORE calling hide()');
      }
    };
    checkWakeOrder(extractNamedFunctionBody(leaseSrc, 'wake'));
    const visMatch = /visibilityState\s*===\s*['"]visible['"]/.exec(leaseSrc);
    if (visMatch) checkWakeOrder(leaseSrc.slice(visMatch.index, visMatch.index + 320));
  }
  return { ok: failures.length === 0, failures };
}

function extractTomlTable(raw, tableHeader) {
  let active = false;
  const out = [];
  for (const rawLine of raw.split(/\r?\n/)) {
    const line = stripTomlComment(rawLine).trim();
    if (!line) continue;
    if (line.startsWith('[')) { active = line === `[${tableHeader}]`; continue; }
    if (active) out.push(line);
  }
  return out.join('\n');
}

export function auditPhase4ManifestAndRouting(repoRoot) {
  const failures = [];
  const releaseBlock = extractTomlTable(readFileOrEmpty(path.join(repoRoot, 'Cargo.toml')), 'profile.release');
  if (!/panic\s*=\s*["']unwind["']/.test(releaseBlock)) failures.push('F1.6a: root Cargo.toml [profile.release] must set panic = "unwind"');
  for (const pid of ['agistack.cloud-edge', 'agistack.cloud-sandbox']) {
    const runtimeTbl = extractTomlTable(readFileOrEmpty(path.join(repoRoot, 'plugins', pid, 'agistack-plugin.toml')), 'runtime');
    if (!/parallel\s*=\s*true\b/.test(runtimeTbl)) failures.push(`F4.3d: plugins/${pid}/agistack-plugin.toml [runtime] must set parallel = true`);
  }
  for (const [pid, cap] of [
    ['agistack.agent-runtime', 'capability:agent-runtime'],
    ['agistack.dev-workspace', 'capability:dev-workspace'],
    ['agistack.tools-workspace', 'capability:workspace-tools'],
  ]) {
    const manifestClean = readFileOrEmpty(path.join(repoRoot, 'plugins', pid, 'agistack-plugin.toml'))
      .split(/\r?\n/).map((line) => stripTomlComment(line)).join('\n');
    const escCap = cap.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    if (!new RegExp(`provides\\s*=\\s*\\[[^\\]]*["']${escCap}["']`).test(manifestClean)) {
      failures.push(`F4.1: plugins/${pid}/agistack-plugin.toml missing active provides "${cap}"`);
    }
  }
  const runtimeSrc = readRustNonTestDir(path.join(repoRoot, 'crates/runtime/src'));
  if (!/(CapabilityRegistry|providers_for_capability|primary_provider_for)/.test(runtimeSrc.combined)) {
    failures.push('F4.1: crates/runtime/src must expose capability provider resolution (CapabilityRegistry / providers_for_capability)');
  }
  const forbiddenIds = ['agistack.agent-runtime', 'agistack.dev-workspace', 'agistack.tools-workspace'];
  for (const crateName of ['api', 'plugins', 'harness']) {
    const scanned = readRustNonTestDir(path.join(repoRoot, 'crates', crateName, 'src'));
    for (const [file, { stripped }] of Object.entries(scanned.byFile)) {
      if (F4_EXEMPT_CATALOG_FILES.has(path.basename(file))) continue;
      for (const pid of forbiddenIds) {
        if (stripped.includes(`"${pid}"`)) failures.push(`F4.1: hardcoded plugin ID "${pid}" in ${path.relative(repoRoot, file)}`);
      }
    }
  }
  return { ok: failures.length === 0, failures };
}

export function auditWorkspaceEnvironment(repoRoot) {
  const failures = [];
  const rustup = spawnSync('rustup', ['target', 'list', '--installed'], { cwd: repoRoot, encoding: 'utf8', timeout: 15_000 });
  if (rustup.status !== 0) failures.push(`ENV-01: rustup target list failed: ${rustup.stderr || rustup.error?.message}`);
  else if (!rustup.stdout.split(/\r?\n/).some((line) => line.trim() === 'wasm32-unknown-unknown')) {
    failures.push('ENV-01: wasm32-unknown-unknown Rust target is not installed');
  }
  if (!fs.existsSync(path.join(repoRoot, 'apps/web/node_modules'))) failures.push('ENV-01: apps/web/node_modules missing (pnpm install not completed)');
  return { ok: failures.length === 0, failures };
}

export function auditCloudPgAndSandboxContracts(repoRoot) {
  const failures = [];
  const portsContainer = readRustNonTestFile(path.join(repoRoot, 'crates/core/src/ports_container.rs'));
  for (const field of ['network_mode', 'memory_bytes', 'nano_cpus', 'readonly_rootfs']) {
    if (!new RegExp(`\\b${field}\\b`).test(portsContainer)) failures.push(`F1.5c: ContainerSpec missing hardened field '${field}' in crates/core/src/ports_container.rs`);
  }
  const pgSrc = readRustNonTestDir(path.join(repoRoot, 'crates/storage-pg/src'));
  const pgMigrations = walkFiles(path.join(repoRoot, 'crates/storage-pg'), (p) => p.endsWith('.sql')).map((f) => fs.readFileSync(f, 'utf8')).join('\n');
  const pgAll = `${pgSrc.combined}\n${pgMigrations}`;

  if (!/PgDurableInboxAdapter|durable_inbox/.test(pgAll)) failures.push('F2.2c: PgDurableInboxAdapter / durable_inbox missing in crates/storage-pg');
  if (!/lease_pool/.test(pgSrc.combined)) failures.push('F2.3b: dedicated lease_pool missing in crates/storage-pg');
  if (!/\blease_epoch\b/.test(readRustNonTestFile(path.join(repoRoot, 'crates/storage-pg/src/checkpoint_store.rs')))) {
    failures.push('F2.3b: checkpoint_store.rs missing lease_epoch fenced writes');
  }
  if (!/PgIdentityStore/.test(pgSrc.combined) || !/PgScopedStorage/.test(pgSrc.combined)) failures.push('F3.1a: PgIdentityStore or PgScopedStoragePort missing in crates/storage-pg');
  if (!/PgStateAuditStore|PgStateStore|PgAuditStore/.test(pgSrc.combined)) failures.push('F3.1b: PgStateAuditStore / PgStateStore / PgAuditStore missing in crates/storage-pg');
  if (!/plugin_scoped_kv/.test(pgAll) || !/consumed_ws_tickets/.test(pgAll)) failures.push('F3.1a/c: PG migrations missing plugin_scoped_kv or consumed_ws_tickets');
  if (!/S3AttachmentStore/.test(readRustNonTestDir(path.join(repoRoot, 'crates/storage-s3/src')).combined)) failures.push('F3.1b: S3AttachmentStore missing in crates/storage-s3');
  if (!/hnsw/i.test(pgAll)) failures.push('F3.1d: pgvector HNSW index missing in crates/storage-pg');
  const cloudEdgeBackend = readRustNonTestDir(path.join(repoRoot, 'plugins/agistack.cloud-edge/backend/src')).combined;
  if (!/LISTEN\b|NOTIFY\b|PgDeviceTunnelBroker/.test(`${pgAll}\n${cloudEdgeBackend}`)) failures.push('F3.2a: PG LISTEN/NOTIFY cross-replica DeviceTunnelBroker missing');

  const sandboxLocal = readRustNonTestDir(path.join(repoRoot, 'crates/sandbox-local/src'));
  for (const secretPath of ['credential-vault', '.ssh', '.aws', '.gnupg']) {
    if (!sandboxLocal.combined.includes(secretPath)) failures.push(`F3.2e: crates/sandbox-local/src missing secret-path read ban for '${secretPath}'`);
  }
  if (!/(handled_access_net|ACCESS_NET_CONNECT_TCP|LANDLOCK_ACCESS_NET)/.test(sandboxLocal.combined)) {
    failures.push('F3.2e: crates/sandbox-local/src missing Landlock network egress enforcement');
  }
  return { ok: failures.length === 0, failures };
}
