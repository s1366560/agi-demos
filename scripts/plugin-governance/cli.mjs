#!/usr/bin/env node
// Read-only CLI entrypoint for AGI Stack plugin version governance:
//   inventory | deps | snapshot-baseline | precheck | plan
// Requires zero signing keys and performs zero repository or market mutations.
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { buildDigestlessBaseline, buildSnapshotBaseline, loadBaseline } from './baseline.mjs';
import { loadChangesets } from './changesets.mjs';
import { detectChanges } from './change-detector.mjs';
import { auditPluginContractChange } from './contract-audit.mjs';
import { affectedPluginsForFiles, resolvePluginGraph } from './dependency-graph.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { createMockMarketAdapter } from './mock-market.mjs';
import { verifyReleasePlan } from './plan-validator.mjs';
import { evaluatePrGovernanceGate } from './pr-gate.mjs';
import { evaluatePublishDispatch } from './publish-dispatch.mjs';
import { PUBLISH_STATE, runPublishStateMachine } from './publish-state-machine.mjs';
import {
  DEFAULT_DESKTOP_RELEASE_REPO,
  evaluatePublisherGate,
  fetchGithubDesktopReleases,
} from './publisher-gate.mjs';
import { buildReleaseStateFromLiveIndex } from './release-state.mjs';
import { parseToml } from './toml.mjs';
import { applyReleasePlanTransaction } from './tx-sync.mjs';
import { buildReleasePlan, formatPlanMarkdown } from './version-planner.mjs';

const USAGE = `Usage: node scripts/plugin-governance/cli.mjs <command> [options]
  inventory          [--root <dir>] [--json]
  deps               [--root <dir>] [--plugin <id>] [--base-ref <ref>] [--changed-files <a,b>] [--json]
  contract-audit     [--root <dir>] [--baseline <file>] [--policy <file>] [--json]
  publisher-gate     [--root <dir>] --v2-index <file> [--policy <file>] [--client-releases <file>] [--trusted-client-keys <file>] [--desktop-release-repo <owner/repo>] [--json]
  init-release-state [--root <dir>] --v2-index <file> [--v2-sig <file>] [--prev-state <file>] [--plan <file>] [--bootstrap] [--record-workspace-digests --source-sha <sha>] [--out <file>] [--skip-sig-verify]
  publish-dispatch   [--root <dir>] --v2-index <file> [--v2-sig <file>] [--require-v2-sig] [--release-state <file>] [--plan <file>] [--policy <file>] [--github-releases <file>] [--out <file>] [--github-output <file>]
  pr-gate            [--root <dir>] [--base-ref <ref>] [--pr-merge] [--changed-files <a,b>] [--mode strict|warn] [--policy <file>]
  snapshot-baseline  [--root <dir>]
  precheck           [--root <dir>] [--baseline <file>] [--base-ref <ref>] [--changed-files <a,b>] [--enforce-contract-audit] [--client-releases <file>] [--trusted-client-keys <file>] [--format json|markdown] [--strict-no-manual-bump]
  plan               [--root <dir>] [--baseline <file>] [--base-ref <ref>] [--changed-files <a,b>] [--enforce-contract-audit] [--client-releases <file>] [--trusted-client-keys <file>] [--source-sha <sha>] [--format json|markdown]
  apply-plan         [--root <dir>] --plan <file> [--dry-run] [--write]
  verify-plan        [--root <dir>] [--plan <file>] [--baseline <file>] [--allow-resume]
  publish-dry-run    [--root <dir>] [--plan <file>] [--baseline <file>] [--client-releases <file>] [--trusted-client-keys <file>]
  (precheck/plan/verify-plan/publish-dry-run/pr-gate auto-load market/release-state.json if present; never touch live credentials or GitHub)`;

function parseFlags(args) {
  const opts = {};
  for (let i = 0; i < args.length; i += 1) {
    const tok = args[i];
    if (!tok.startsWith('--')) throw new Error(`Unexpected positional argument: ${tok}`);
    const eq = tok.indexOf('=');
    if (eq > 0) {
      opts[tok.slice(2, eq)] = tok.slice(eq + 1);
      continue;
    }
    const key = tok.slice(2);
    const next = args[i + 1];
    if (next !== undefined && !next.startsWith('--')) {
      opts[key] = next;
      i += 1;
    } else {
      opts[key] = true;
    }
  }
  return opts;
}

function runInventory(root, opts) {
  const inv = loadWorkspaceInventory(root);
  const payload = {
    repo_root: inv.repoRoot,
    toolchain: inv.toolchain,
    trusted_publisher_key_ids: inv.trustedPublisherKeyIds,
    official_count: inv.officialPlugins.length,
    curated_count: inv.curatedPlugins.length,
    plugins: inv.allPlugins.map((p) => ({
      id: p.id,
      origin: p.origin,
      version: p.version,
      exported_versions: p.exportedVersions,
      schema_version: p.schemaVersion,
      kind: p.kind,
      has_ui: p.hasUi,
      mcp_programs: p.mcpPrograms,
      version_parity_errors: p.versionParityErrors,
    })),
  };
  if (opts.json) {
    process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
    return 0;
  }
  process.stdout.write(
    `Official plugins: ${payload.official_count}, Curated plugins: ${payload.curated_count}, `
    + `Rust ${inv.toolchain.rustChannel}, Node ${inv.toolchain.nodeVersion}, Host API ${inv.toolchain.hostApiVersion}\n`,
  );
  for (const p of payload.plugins) {
    process.stdout.write(`  - ${p.id}@${p.version} [${p.origin}/${p.kind}]\n`);
  }
  return 0;
}

function runDeps(root, opts) {
  const inv = loadWorkspaceInventory(root);
  const graph = resolvePluginGraph(root, inv);
  if (opts['changed-files']) {
    const files = String(opts['changed-files']).split(',').map((s) => s.trim()).filter(Boolean);
    const baseRef = typeof opts['base-ref'] === 'string' ? opts['base-ref'] : null;
    const impacts = affectedPluginsForFiles(graph, files, { baseRef });
    const affected = Object.fromEntries([...impacts.entries()].sort(([a], [b]) => a.localeCompare(b)));
    const payload = { changed_files: files, affected_count: impacts.size, affected };
    process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
    return 0;
  }
  const selected = opts.plugin ? [graph.nodes.get(opts.plugin)].filter(Boolean) : [...graph.nodes.values()];
  if (opts.plugin && selected.length === 0) throw new Error(`Unknown plugin '${opts.plugin}'`);
  const payload = selected.map((n) => ({
    id: n.id,
    origin: n.origin,
    kind: n.kind,
    target_variants: n.targetVariants,
    workspace_crates: n.workspaceCrateDirs,
    ui_contracts: n.uiContractDirs,
    lock_crates_count: n.lockSubgraph.length,
    ui_lock_packages_count: n.uiLockSubgraph.length,
    input_digest: n.inputDigest,
    content_digest: n.contentDigest,
  }));
  process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
  return 0;
}

function readBaseRefVersions(root, baseRef, officialPlugins) {
  const baseVersions = {};
  for (const plugin of officialPlugins) {
    try {
      const raw = execFileSync('git', ['show', `${baseRef}:${plugin.dir}/agistack-plugin.toml`], {
        cwd: root,
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'ignore'],
      });
      const parsed = parseToml(raw);
      if (typeof parsed.version === 'string') baseVersions[plugin.id] = parsed.version;
    } catch {
      // Brand-new plugin not yet present on baseRef
    }
  }
  return baseVersions;
}

function readGitChangedFiles(root, baseRef) {
  const files = new Set();
  const diffOut = execFileSync('git', ['diff', '--name-only', baseRef], {
    cwd: root,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'ignore'],
  });
  for (const line of diffOut.split(/\r?\n/)) {
    if (line.trim()) files.add(line.trim());
  }
  const untrackedOut = execFileSync('git', ['ls-files', '--others', '--exclude-standard'], {
    cwd: root,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'ignore'],
  });
  for (const line of untrackedOut.split(/\r?\n/)) {
    if (line.trim()) files.add(line.trim());
  }
  return [...files].sort();
}

function runPlanMode(root, opts, mode) {
  const inv = loadWorkspaceInventory(root);
  const graph = resolvePluginGraph(root, inv);
  const baseVersions = typeof opts['base-ref'] === 'string'
    ? readBaseRefVersions(root, opts['base-ref'], inv.officialPlugins)
    : null;
  let changedFilesList = opts['changed-files'] !== undefined
    ? (opts['changed-files'] === true
      ? []
      : String(opts['changed-files']).split(',').map((s) => s.trim()).filter(Boolean))
    : null;
  if (!changedFilesList && typeof opts['base-ref'] === 'string') {
    changedFilesList = readGitChangedFiles(root, opts['base-ref']);
  }

  const defaultStatePath = path.join(root, 'market/release-state.json');
  let baseline;
  if (opts.baseline) {
    baseline = loadBaseline(path.resolve(root, String(opts.baseline)), {
      trustedKeyIds: inv.trustedPublisherKeyIds,
    });
  } else if (existsSync(defaultStatePath)) {
    baseline = loadBaseline(defaultStatePath, {
      trustedKeyIds: inv.trustedPublisherKeyIds,
    });
  } else if (changedFilesList !== null) {
    baseline = buildDigestlessBaseline(inv, baseVersions);
  } else {
    throw new Error(
      `Cannot run '${mode}' without a comparison baseline: pass --baseline <file>, create market/release-state.json, or supply --base-ref <ref> / --changed-files <a,b>.`,
    );
  }

  const changesets = loadChangesets(root, { knownPluginIds: new Set(inv.byId.keys()) });
  const diffBaseRef = typeof opts['base-ref'] === 'string' ? opts['base-ref'] : null;
  const changedFilesImpact = changedFilesList !== null
    ? affectedPluginsForFiles(graph, changedFilesList, { baseRef: diffBaseRef })
    : null;
  const detections = detectChanges({
    inventory: inv,
    graph,
    baseline,
    changesets,
    baseVersions,
    changedFilesImpact,
    mode,
  });
  const { clientReleases, trustedClientKeys } = loadClientReadinessInputs(root, opts);
  const policyPath = typeof opts.policy === 'string'
    ? path.resolve(root, opts.policy)
    : path.join(root, 'market/host-compatibility.json');
  const hostCompatibilityPolicy = existsSync(policyPath)
    ? JSON.parse(readFileSync(policyPath, 'utf8'))
    : null;
  const plan = buildReleasePlan({
    inventory: inv,
    graph,
    baseline,
    changesets,
    detections,
    mode,
    sourceSha: typeof opts['source-sha'] === 'string' ? opts['source-sha'] : null,
    strictNoManualVersionBump: opts['strict-no-manual-bump'] === true,
    enforceContractAudit: opts['enforce-contract-audit'] === true || Array.isArray(clientReleases),
    hostCompatibilityPolicy,
    clientReleases,
    trustedClientKeys,
  });
  const format = opts.format === 'markdown' ? 'markdown' : 'json';
  if (format === 'markdown') {
    process.stdout.write(formatPlanMarkdown(plan));
  } else {
    process.stdout.write(`${JSON.stringify(plan, null, 2)}\n`);
  }
  return plan.status === 'BLOCKED' ? 1 : 0;
}

function loadRequiredBaseline(root, opts, inv, command) {
  const defaultStatePath = path.join(root, 'market/release-state.json');
  if (opts.baseline) {
    return loadBaseline(path.resolve(root, String(opts.baseline)), {
      trustedKeyIds: inv.trustedPublisherKeyIds,
    });
  }
  if (existsSync(defaultStatePath)) {
    return loadBaseline(defaultStatePath, {
      trustedKeyIds: inv.trustedPublisherKeyIds,
    });
  }
  throw new Error(`Command '${command}' requires --baseline <file> or an existing market/release-state.json`);
}

function runApplyPlan(root, opts) {
  if (!opts.plan || typeof opts.plan !== 'string') {
    throw new Error("Command 'apply-plan' requires --plan <file>");
  }
  const inv = loadWorkspaceInventory(root);
  const planDoc = JSON.parse(readFileSync(path.resolve(root, opts.plan), 'utf8'));
  const dryRun = opts.write !== true;
  const result = applyReleasePlanTransaction({
    repoRoot: root,
    plan: planDoc,
    inventory: inv,
    dryRun,
  });
  process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
  return 0;
}

function runInitReleaseState(root, opts) {
  if (typeof opts['v2-index'] !== 'string') {
    throw new Error("Command 'init-release-state' requires --v2-index <file>");
  }
  const v2Path = path.resolve(root, opts['v2-index']);
  const sigPath = typeof opts['v2-sig'] === 'string'
    ? path.resolve(root, opts['v2-sig'])
    : `${v2Path}.sig`;
  const requireSignature = opts['skip-sig-verify'] !== true;
  const includeWorkspaceDigests = opts['record-workspace-digests'] === true;
  const bootstrapOnly = opts.bootstrap === true;
  const v2Bytes = readFileSync(v2Path);
  const v2SigBytes = existsSync(sigPath) ? readFileSync(sigPath) : null;
  const sourceSha = typeof opts['source-sha'] === 'string' ? opts['source-sha'] : null;

  let prevState = null;
  let fulfilledPlan = null;
  if (!bootstrapOnly) {
    const prevPath = typeof opts['prev-state'] === 'string'
      ? path.resolve(root, opts['prev-state'])
      : path.join(root, 'market/release-state.json');
    if (existsSync(prevPath)) prevState = JSON.parse(readFileSync(prevPath, 'utf8'));
    const planPath = typeof opts.plan === 'string'
      ? path.resolve(root, opts.plan)
      : path.join(root, 'market/release-plan.json');
    if (existsSync(planPath)) fulfilledPlan = JSON.parse(readFileSync(planPath, 'utf8'));
  }

  const state = buildReleaseStateFromLiveIndex({
    repoRoot: root,
    v2Bytes,
    v2SigBytes,
    prevState,
    fulfilledPlan,
    sourceSha,
    includeWorkspaceDigests,
    requireSignature,
  });
  const text = `${JSON.stringify(state, null, 2)}\n`;
  if (typeof opts.out === 'string') {
    const outPath = path.resolve(root, opts.out);
    mkdirSync(path.dirname(outPath), { recursive: true });
    writeFileSync(outPath, text, 'utf8');
  } else {
    process.stdout.write(text);
  }
  return 0;
}

function runPublishDispatch(root, opts) {
  if (typeof opts['v2-index'] !== 'string') {
    throw new Error("Command 'publish-dispatch' requires --v2-index <file>");
  }
  const v2Path = path.resolve(root, opts['v2-index']);
  const v2Bytes = readFileSync(v2Path);
  const requireV2Signature = opts['require-v2-sig'] === true || typeof opts['v2-sig'] === 'string';
  const sigPath = typeof opts['v2-sig'] === 'string'
    ? path.resolve(root, opts['v2-sig'])
    : `${v2Path}.sig`;
  const v2SigBytes = requireV2Signature && existsSync(sigPath) ? readFileSync(sigPath) : null;
  const githubReleases = typeof opts['github-releases'] === 'string'
    ? JSON.parse(readFileSync(path.resolve(root, opts['github-releases']), 'utf8'))
    : null;
  const result = evaluatePublishDispatch({
    repoRoot: root,
    v2Bytes,
    v2SigBytes,
    requireV2Signature,
    releaseStatePath: typeof opts['release-state'] === 'string' ? opts['release-state'] : 'market/release-state.json',
    planPath: typeof opts.plan === 'string' ? opts.plan : 'market/release-plan.json',
    policyPath: typeof opts.policy === 'string' ? opts.policy : 'market/host-compatibility.json',
    githubReleases,
  });
  const text = `${JSON.stringify(result, null, 2)}\n`;
  if (typeof opts.out === 'string') {
    const outPath = path.resolve(root, opts.out);
    mkdirSync(path.dirname(outPath), { recursive: true });
    writeFileSync(outPath, text, 'utf8');
  }
  if (typeof opts['github-output'] === 'string') {
    const ghOut = [
      `status=${result.status}`,
      `mode=${result.mode}`,
      `publish_count=${result.publish_targets.length}`,
      `needs_mcp_build=${result.needs_mcp_build ? 'true' : 'false'}`,
    ].join('\n');
    writeFileSync(opts['github-output'], `${ghOut}\n`, { flag: 'a' });
  }
  process.stdout.write(text);
  return result.status === 'READY' ? 0 : 1;
}

function runPrGate(root, opts) {
  const changedFiles = typeof opts['changed-files'] === 'string'
    ? String(opts['changed-files']).split(',').map((s) => s.trim()).filter(Boolean)
    : null;
  const mode = opts.mode === 'warn' ? 'warn' : 'strict';
  const result = evaluatePrGovernanceGate({
    repoRoot: root,
    baseRef: typeof opts['base-ref'] === 'string' ? opts['base-ref'] : undefined,
    changedFiles,
    prMerge: opts['pr-merge'] === true,
    mode,
    policyPath: typeof opts.policy === 'string' ? opts.policy : 'market/host-compatibility.json',
  });
  process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
  return result.status === 'BLOCKED' ? 1 : 0;
}

function runVerifyPlan(root, opts) {
  const inv = loadWorkspaceInventory(root);
  const baseline = loadRequiredBaseline(root, opts, inv, 'verify-plan');
  const planPath = typeof opts.plan === 'string' ? opts.plan : 'market/release-plan.json';
  const policyPath = typeof opts.policy === 'string'
    ? path.resolve(root, opts.policy)
    : path.join(root, 'market/host-compatibility.json');
  const hostCompatibilityPolicy = existsSync(policyPath)
    ? JSON.parse(readFileSync(policyPath, 'utf8'))
    : null;
  const result = verifyReleasePlan({
    repoRoot: root,
    planPath,
    liveBaseline: baseline,
    allowAlreadyPublishedSameVersion: opts['allow-resume'] === true,
    hostCompatibilityPolicy,
  });
  process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
  return result.valid ? 0 : 1;
}

function loadClientReadinessInputs(root, opts) {
  let clientReleases = null;
  if (typeof opts['client-releases'] === 'string') {
    const parsed = JSON.parse(readFileSync(path.resolve(root, opts['client-releases']), 'utf8'));
    if (!Array.isArray(parsed)) {
      throw new Error(`--client-releases file '${opts['client-releases']}' must contain a JSON array`);
    }
    clientReleases = parsed;
  }
  const trustedClientKeys = typeof opts['trusted-client-keys'] === 'string'
    ? JSON.parse(readFileSync(path.resolve(root, opts['trusted-client-keys']), 'utf8'))
    : null;
  return { clientReleases, trustedClientKeys };
}

function runPublishDryRun(root, opts) {
  const inv = loadWorkspaceInventory(root);
  const baseline = loadRequiredBaseline(root, opts, inv, 'publish-dry-run');
  const planPath = typeof opts.plan === 'string' ? opts.plan : 'market/release-plan.json';
  const { clientReleases, trustedClientKeys } = loadClientReadinessInputs(root, opts);
  const adapter = createMockMarketAdapter({
    initialBaseline: baseline,
    trustedKeyId: inv.trustedPublisherKeyIds[0] ?? null,
    clientReleases,
    trustedClientKeys,
    dryRun: true,
  });
  const receipt = runPublishStateMachine({
    repoRoot: root,
    planPath,
    adapter,
  });
  process.stdout.write(`${JSON.stringify(receipt, null, 2)}\n`);
  return receipt.state === PUBLISH_STATE.COMPLETED ? 0 : 1;
}

function runContractAudit(root, opts) {
  const inv = loadWorkspaceInventory(root);
  const defaultStatePath = path.join(root, 'market/release-state.json');
  const baseline = opts.baseline
    ? loadBaseline(path.resolve(root, String(opts.baseline)), { trustedKeyIds: inv.trustedPublisherKeyIds })
    : existsSync(defaultStatePath)
      ? loadBaseline(defaultStatePath, { trustedKeyIds: inv.trustedPublisherKeyIds })
      : null;
  const policyPath = typeof opts.policy === 'string'
    ? path.resolve(root, opts.policy)
    : path.join(root, 'market/host-compatibility.json');
  const hostCompatibilityPolicy = existsSync(policyPath)
    ? JSON.parse(readFileSync(policyPath, 'utf8'))
    : null;
  const results = inv.officialPlugins.map((plugin) => {
    const basePkg = baseline?.packages?.[plugin.id] ?? null;
    const audit = auditPluginContractChange({
      manifest: plugin.manifest,
      baselinePackage: basePkg,
      hostCompatibilityPolicy,
    });
    return {
      plugin_id: plugin.id,
      version: plugin.version,
      service_names: plugin.serviceNames,
      ...audit,
    };
  });
  const blockedCount = results.filter((r) => r.blocked).length;
  const payload = {
    repo_root: inv.repoRoot,
    total_official: results.length,
    blocked: blockedCount,
    results,
  };
  process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
  return blockedCount > 0 ? 1 : 0;
}

async function runPublisherGate(root, opts) {
  if (typeof opts['v2-index'] !== 'string') {
    throw new Error("Command 'publisher-gate' requires --v2-index <file>");
  }
  const inv = loadWorkspaceInventory(root);
  const v2Index = JSON.parse(readFileSync(path.resolve(root, opts['v2-index']), 'utf8'));
  const policyPath = typeof opts.policy === 'string'
    ? path.resolve(root, opts.policy)
    : path.join(root, 'market/host-compatibility.json');
  const policy = JSON.parse(readFileSync(policyPath, 'utf8'));
  const keysPath = typeof opts['trusted-client-keys'] === 'string'
    ? path.resolve(root, opts['trusted-client-keys'])
    : path.join(root, 'apps/desktop/update-trusted-keys.json');
  const trustedClientKeys = existsSync(keysPath)
    ? JSON.parse(readFileSync(keysPath, 'utf8'))
    : {};
  let clientReleases = [];
  const desktopReleaseRepo = typeof opts['desktop-release-repo'] === 'string'
    ? opts['desktop-release-repo']
    : typeof opts['github-repo'] === 'string'
      ? opts['github-repo']
      : DEFAULT_DESKTOP_RELEASE_REPO;
  let result;
  if (typeof opts['client-releases'] === 'string') {
    const parsed = JSON.parse(readFileSync(path.resolve(root, opts['client-releases']), 'utf8'));
    if (!Array.isArray(parsed)) {
      throw new Error(`--client-releases file '${opts['client-releases']}' must contain a JSON array`);
    }
    clientReleases = parsed;
    result = evaluatePublisherGate({
      inventory: inv,
      v2Index,
      policy,
      clientReleases,
      trustedClientKeys,
    });
  } else {
    // Run offline contract/continuity/rollback checks first so deterministic local
    // blockers (e.g. BLOCK_DROPPED_SERVICE_CONTRACT) fail immediately without network I/O;
    // only fetch live Desktop Releases when at least one plugin reaches Client-First gating.
    const offlineResult = evaluatePublisherGate({
      inventory: inv,
      v2Index,
      policy,
      clientReleases: [],
      trustedClientKeys,
    });
    const needsLiveClientFeed = offlineResult.blockers.some((b) => b.code === 'BLOCK_CLIENT_NOT_RELEASED');
    if (needsLiveClientFeed) {
      clientReleases = await fetchGithubDesktopReleases({ repo: desktopReleaseRepo });
      result = evaluatePublisherGate({
        inventory: inv,
        v2Index,
        policy,
        clientReleases,
        trustedClientKeys,
      });
    } else {
      result = offlineResult;
    }
  }
  process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
  return result.status === 'READY' ? 0 : 1;
}

export function runCli(argv) {
  const [command, ...rest] = argv;
  if (!command || command === '--help' || command === '-h') {
    process.stdout.write(`${USAGE}\n`);
    return 0;
  }
  const opts = parseFlags(rest);
  const root = opts.root ? path.resolve(String(opts.root)) : process.cwd();
  switch (command) {
    case 'inventory':
      return runInventory(root, opts);
    case 'deps':
      return runDeps(root, opts);
    case 'contract-audit':
      return runContractAudit(root, opts);
    case 'publisher-gate':
      return runPublisherGate(root, opts);
    case 'init-release-state':
      return runInitReleaseState(root, opts);
    case 'publish-dispatch':
      return runPublishDispatch(root, opts);
    case 'pr-gate':
      return runPrGate(root, opts);
    case 'snapshot-baseline': {
      const inv = loadWorkspaceInventory(root);
      const graph = resolvePluginGraph(root, inv);
      process.stdout.write(`${JSON.stringify(buildSnapshotBaseline(inv, graph), null, 2)}\n`);
      return 0;
    }
    case 'precheck':
      return runPlanMode(root, opts, 'pr-precheck');
    case 'plan':
      return runPlanMode(root, opts, 'plan');
    case 'apply-plan':
      return runApplyPlan(root, opts);
    case 'verify-plan':
      return runVerifyPlan(root, opts);
    case 'publish-dry-run':
      return runPublishDryRun(root, opts);
    default:
      throw new Error(`Unknown command '${command}'.\n${USAGE}`);
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  Promise.resolve()
    .then(() => runCli(process.argv.slice(2)))
    .then((code) => {
      process.exitCode = code;
    })
    .catch((err) => {
      process.stderr.write(`ERROR: ${err instanceof Error ? err.message : String(err)}\n`);
      process.exitCode = 1;
    });
}
