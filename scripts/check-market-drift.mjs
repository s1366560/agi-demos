#!/usr/bin/env node
// Pure-Node fail-closed drift detector for scheduled Plugin Market Index runs.
// Verifies live v1/v2 indexes, detached Ed25519 signatures, compatibility policy,
// checked-in official plugin manifests, and GitHub Releases asset parity without
// compiling Rust or installing node_modules. Any mismatch or error fails closed
// to needs_publish=true so the full build-and-verify pipeline runs.
import { createHash, createPublicKey, verify as cryptoVerify } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { appendFileSync, existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { checkDualIndexPublication, loadCompatibilityPolicy } from './check-market-publication.mjs';
import { extractCuratedPlugins } from './plugin-governance/inventory.mjs';
import { compareSemver, isPrerelease } from './plugin-governance/semver.mjs';
import { parseToml } from './plugin-governance/toml.mjs';

const ED25519_SPKI_PREFIX = Buffer.from('302a300506032b6570032100', 'hex');
const DEFAULT_BASE_URL = 'https://s1366560.github.io/agi-stack';
const KEY_ID_RE = /^[a-f0-9]{32}$/;
const SHA256_RE = /^[a-f0-9]{64}$/;

export function keyIdFromPublicKey(rawPubKey) {
  return createHash('sha256').update(rawPubKey).digest('hex').slice(0, 32);
}

export function loadTrustedPublisherKeys(keysPath) {
  const doc = JSON.parse(readFileSync(keysPath, 'utf8'));
  const trusted = new Map();
  if (Array.isArray(doc)) {
    for (const entry of doc) {
      if (typeof entry !== 'string' || !entry.trim()) continue;
      const raw = Buffer.from(entry.trim(), 'base64');
      if (raw.length === 32) trusted.set(keyIdFromPublicKey(raw), raw);
    }
  } else if (doc && typeof doc === 'object') {
    for (const [keyId, val] of Object.entries(doc)) {
      const b64 = typeof val === 'string' ? val : val?.public_key_ed25519;
      if (typeof b64 !== 'string' || !b64.trim()) continue;
      const raw = Buffer.from(b64.trim(), 'base64');
      if (raw.length !== 32) throw new Error(`Invalid Ed25519 key length for ${keyId}`);
      const derived = keyIdFromPublicKey(raw);
      if (derived !== keyId) throw new Error(`Trusted key ID mismatch: ${keyId} != ${derived}`);
      trusted.set(derived, raw);
    }
  }
  if (trusted.size === 0) throw new Error(`No trusted publisher keys loaded from ${keysPath}`);
  return trusted;
}

export function verifyDetachedIndexSignature(payloadBytes, sigBytes, trustedKeys) {
  if (!Buffer.isBuffer(payloadBytes) || payloadBytes.length === 0) {
    throw new Error('Empty index payload');
  }
  if (!Buffer.isBuffer(sigBytes) || sigBytes.length === 0 || sigBytes.length > 4096) {
    throw new Error('Missing or oversized detached signature');
  }
  const record = JSON.parse(sigBytes.toString('utf8'));
  if (!record || typeof record !== 'object' || Array.isArray(record)) {
    throw new Error('Malformed signature JSON object');
  }
  const keys = Object.keys(record).sort();
  if (keys.join(',') !== 'created_at_utc,key_id,public_key_ed25519,signature') {
    throw new Error(`Unexpected signature envelope keys: ${keys.join(', ')}`);
  }
  const { key_id: keyId, public_key_ed25519: pubB64, created_at_utc: createdAt, signature: sigB64 } = record;
  if (typeof keyId !== 'string' || typeof pubB64 !== 'string' || typeof createdAt !== 'string' || typeof sigB64 !== 'string') {
    throw new Error('Signature envelope missing required fields');
  }
  if (!createdAt.endsWith('Z') || Number.isNaN(Date.parse(createdAt))) {
    throw new Error(`Invalid signature timestamp: ${createdAt}`);
  }
  const rawPub = Buffer.from(pubB64.trim(), 'base64');
  if (rawPub.length !== 32) throw new Error('Invalid Ed25519 public key length');
  if (keyIdFromPublicKey(rawPub) !== keyId) {
    throw new Error(`Signature key_id ${keyId} does not match embedded public key`);
  }
  const trustedRaw = trustedKeys.get(keyId);
  if (!trustedRaw || !trustedRaw.equals(rawPub)) {
    throw new Error(`Untrusted market index signer: ${keyId}`);
  }
  const sig = Buffer.from(sigB64.trim(), 'base64');
  const pubKey = createPublicKey({
    key: Buffer.concat([ED25519_SPKI_PREFIX, rawPub]),
    format: 'der',
    type: 'spki',
  });
  if (!cryptoVerify(null, payloadBytes, pubKey, sig)) {
    throw new Error(`Ed25519 signature verification failed for signer ${keyId}`);
  }
  return { keyId, createdAt };
}

export function readOfficialPluginManifests(pluginsDir) {
  const dirs = readdirSync(pluginsDir)
    .filter((name) => name.startsWith('agistack.') && existsSync(path.join(pluginsDir, name, 'agistack-plugin.toml')))
    .sort();
  if (dirs.length === 0) throw new Error(`No official plugin manifests found in ${pluginsDir}`);
  return dirs.map((name) => {
    const manifestPath = path.join(pluginsDir, name, 'agistack-plugin.toml');
    const parsed = parseToml(readFileSync(manifestPath, 'utf8'));
    if (parsed.id !== name || typeof parsed.version !== 'string' || !parsed.version) {
      throw new Error(`Invalid plugin manifest identity in ${manifestPath}`);
    }
    return { id: parsed.id, version: parsed.version };
  });
}

export function readCuratedPluginManifests(repoRoot) {
  const catalogPath = path.join(repoRoot, 'crates/plugins/src/builtin_catalog.rs');
  if (!existsSync(catalogPath)) {
    throw new Error(`Missing curated plugin catalog at ${catalogPath}`);
  }
  const src = readFileSync(catalogPath, 'utf8');
  const entries = extractCuratedPlugins(repoRoot);
  if (entries.length === 0) {
    throw new Error(`No curated plugin entries parsed from ${catalogPath}`);
  }
  const catalogFnMatch = /pub\s+fn\s+official_curated_plugins\s*\(\s*\)\s*->\s*Vec<CuratedPluginEntry>\s*\{[\s\S]*?vec!\s*\[([\s\S]*?)\]/.exec(src);
  if (!catalogFnMatch) {
    throw new Error(`Unable to locate official_curated_plugins() vector in ${catalogPath}`);
  }
  const declaredCalls = [...catalogFnMatch[1].matchAll(/\b([a-z0-9_]+)\s*\(\s*\)/g)].map((m) => m[1]);
  if (declaredCalls.length !== entries.length) {
    throw new Error(
      `Curated catalog parse mismatch in ${catalogPath}: official_curated_plugins() declared ${declaredCalls.length} entries (${declaredCalls.join(', ')}), parsed ${entries.length}`,
    );
  }
  const seenIds = new Set();
  for (const entry of entries) {
    if (seenIds.has(entry.id)) {
      throw new Error(`Duplicate curated plugin id '${entry.id}' in ${catalogPath}`);
    }
    seenIds.add(entry.id);
    if (entry.versionParityErrors?.length > 0) {
      throw new Error(entry.versionParityErrors.join('; '));
    }
  }
  return entries.map((entry) => ({
    id: entry.id,
    version: entry.version,
    exportedVersions: [...entry.exportedVersions],
    versionParityErrors: [...(entry.versionParityErrors ?? [])],
  }));
}

export function parseGitReleaseSources(sourcesYamlText) {
  const repos = [];
  const lines = sourcesYamlText.split(/\r?\n/);
  let currentKind = null;
  for (const rawLine of lines) {
    const line = rawLine.replace(/#.*$/, '').trim();
    if (!line || line === 'sources:' || line.startsWith('trusted_keys:')) continue;
    const kindMatch = line.match(/^-\s*kind:\s*(\S+)$/);
    if (kindMatch) {
      currentKind = kindMatch[1].replace(/^['"]|['"]$/g, '');
      if (currentKind !== 'git') {
        throw new Error(`Unsupported source kind '${currentKind}' for schedule drift preflight`);
      }
      continue;
    }
    const urlMatch = line.match(/^url:\s*(\S+)$/);
    if (urlMatch && currentKind === 'git') {
      const url = urlMatch[1].replace(/^['"]|['"]$/g, '');
      const ghMatch = url.match(/^https:\/\/api\.github\.com\/repos\/([^/]+\/[^/]+)\/releases(?:\?.*)?$/);
      if (!ghMatch) {
        throw new Error(`Unsupported git release source URL '${url}' for schedule drift preflight`);
      }
      repos.push(ghMatch[1]);
      currentKind = null;
      continue;
    }
    throw new Error(`Unrecognized market/sources.yaml directive: ${line}`);
  }
  if (repos.length === 0) throw new Error('No git release sources parsed from market/sources.yaml');
  return repos;
}

export function readPublishedReleasesFromState(repoRoot, releaseStatePath, releasePlan = null) {
  const state = JSON.parse(readFileSync(releaseStatePath, 'utf8'));
  if (!state || typeof state !== 'object' || state.schema_version !== 1 || !state.packages || typeof state.packages !== 'object') {
    throw new Error(`Invalid market release state at ${releaseStatePath}`);
  }
  const workspaceOfficial = new Set(readOfficialPluginManifests(path.join(repoRoot, 'plugins')).map((p) => p.id));
  const workspaceCurated = new Map(readCuratedPluginManifests(repoRoot).map((c) => [c.id, c]));
  const plannedById = new Map();
  if (releasePlan && typeof releasePlan === 'object' && Array.isArray(releasePlan.items)) {
    for (const item of releasePlan.items) {
      if (item?.action === 'publish' && typeof item.plugin_id === 'string' && typeof item.to_version === 'string') {
        plannedById.set(item.plugin_id, item);
      }
    }
  }
  const officialById = new Map();
  const curatedById = new Map();
  for (const id of Object.keys(state.packages).sort()) {
    const pkg = state.packages[id];
    if (!pkg || typeof pkg !== 'object') throw new Error(`Malformed release-state entry for ${id}`);
    const activeVersion = pkg.latest_stable_version ?? pkg.latest_prerelease_version;
    if (typeof activeVersion !== 'string' || !activeVersion) {
      throw new Error(`Release-state entry for ${id} has no active version`);
    }
    const planned = plannedById.get(id) ?? null;
    if (pkg.kind === 'official') {
      if (!workspaceOfficial.has(id)) {
        throw new Error(`Published official plugin '${id}' in ${releaseStatePath} is missing from plugins/`);
      }
      officialById.set(id, planned ? planned.to_version : activeVersion);
    } else if (pkg.kind === 'curated') {
      const ws = workspaceCurated.get(id);
      if (!ws) throw new Error(`Published curated plugin '${id}' in ${releaseStatePath} is missing from builtin_catalog.rs`);
      const exportedSet = new Set(
        Array.isArray(pkg.exported_versions) && pkg.exported_versions.length > 0
          ? pkg.exported_versions
          : ws.exportedVersions,
      );
      if (planned) exportedSet.add(planned.to_version);
      const exported = [...exportedSet].sort((a, b) => compareSemver(a, b));
      const stable = exported.filter((v) => !isPrerelease(v));
      const nextActive = stable.length > 0
        ? [...stable].sort((a, b) => compareSemver(b, a))[0]
        : [...exported].sort((a, b) => compareSemver(b, a))[0];
      curatedById.set(id, {
        id,
        version: nextActive,
        exportedVersions: exported,
        versionParityErrors: [...(ws.versionParityErrors ?? [])],
      });
    }
  }
  // Overlay any brand-new planned official plugin not yet recorded in release-state.json.
  for (const [id, item] of plannedById.entries()) {
    if (item.origin === 'official' && !officialById.has(id)) {
      if (!workspaceOfficial.has(id)) {
        throw new Error(`Planned official plugin '${id}' is missing from plugins/`);
      }
      officialById.set(id, item.to_version);
    }
  }
  const officialReleases = [...officialById.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([id, version]) => ({ id, version }));
  const curatedReleases = [...curatedById.values()].sort((a, b) => a.id.localeCompare(b.id));
  if (officialReleases.length === 0) throw new Error(`No published official plugins found in ${releaseStatePath}`);
  return { officialReleases, curatedReleases };
}

export function evaluateMarketDrift({
  v1Bytes,
  v1SigBytes,
  v2Bytes,
  v2SigBytes,
  trustedKeys,
  policy,
  officialReleases,
  curatedReleases = [],
  githubReleases,
  releasePlan = null,
}) {
  const v1Sig = verifyDetachedIndexSignature(v1Bytes, v1SigBytes, trustedKeys);
  const v2Sig = verifyDetachedIndexSignature(v2Bytes, v2SigBytes, trustedKeys);
  if (v1Sig.keyId !== v2Sig.keyId) {
    return { needsPublish: true, reason: `Dual-index signer mismatch: v1=${v1Sig.keyId} vs v2=${v2Sig.keyId}` };
  }

  const v1 = JSON.parse(v1Bytes.toString('utf8'));
  const v2 = JSON.parse(v2Bytes.toString('utf8'));

  checkDualIndexPublication({ v1, v2, policy, releases: officialReleases });

  const generatedAtMs = Date.parse(v2.generated_at);
  if (Number.isNaN(generatedAtMs)) {
    return { needsPublish: true, reason: `Invalid v2.generated_at timestamp: ${String(v2.generated_at)}` };
  }

  // Build map of published non-draft .agipkg assets on GitHub Releases.
  const publishedUrls = new Map();
  const publishedByTag = new Map();
  for (const rel of githubReleases) {
    if (!rel || rel.draft === true) continue;
    const tag = String(rel.tag_name ?? '');
    for (const asset of rel.assets ?? []) {
      const name = String(asset?.name ?? '');
      const url = String(asset?.browser_download_url ?? '');
      if (!name.endsWith('.agipkg') || !url) continue;
      publishedUrls.set(url, { tag, name, updatedAt: asset.updated_at ?? rel.published_at ?? null });
      if (!publishedByTag.has(tag)) publishedByTag.set(tag, new Set());
      publishedByTag.get(tag).add(name);
    }
  }

  // If a checked-in market/release-plan.json has unfulfilled publish items, trigger publish repair.
  if (releasePlan && typeof releasePlan === 'object' && Array.isArray(releasePlan.items)) {
    const v2PkgMap = new Map((v2.packages ?? []).map((pkg) => [pkg.id, pkg]));
    const pending = [];
    for (const item of releasePlan.items) {
      if (item?.action !== 'publish') continue;
      const tag = `${item.plugin_id}@${item.to_version}`;
      const expectedAsset = `${item.plugin_id}-${item.to_version}.agipkg`;
      const inReleases = Boolean(publishedByTag.get(tag)?.has(expectedAsset));
      const inV2 = Boolean(v2PkgMap.get(item.plugin_id)?.versions?.some((v) => v.version === item.to_version));
      if (!inReleases || !inV2) {
        pending.push(tag);
      }
    }
    if (pending.length > 0) {
      return {
        needsPublish: true,
        reason: `Unfulfilled release plan ${String(releasePlan.plan_id ?? 'unknown')} has pending publish item(s): ${pending.join(', ')}`,
      };
    }
  }

  // Verify every checked-in official plugin release exists on GitHub Releases.
  for (const { id, version } of officialReleases) {
    const tag = `${id}@${version}`;
    const expectedAsset = `${id}-${version}.agipkg`;
    if (!publishedByTag.get(tag)?.has(expectedAsset)) {
      return { needsPublish: true, reason: `Missing GitHub Release asset ${expectedAsset} under tag ${tag}` };
    }
  }

  // Verify every curated plugin source version (and exported clone) exists on GitHub Releases and in live indexes.
  const v1ById = new Map((v1.packages ?? []).map((pkg) => [pkg.id, pkg]));
  const v2ById = new Map((v2.packages ?? []).map((pkg) => [pkg.id, pkg]));
  const legacyCaps = policy?.legacy_v1_caps ?? {};
  let curatedVersionCount = 0;
  for (const curated of curatedReleases) {
    if (Array.isArray(curated.versionParityErrors) && curated.versionParityErrors.length > 0) {
      return { needsPublish: true, reason: `Curated source parity error for ${curated.id}: ${curated.versionParityErrors.join('; ')}` };
    }
    const versions = Array.isArray(curated.exportedVersions) && curated.exportedVersions.length > 0
      ? curated.exportedVersions
      : (typeof curated.version === 'string' && curated.version ? [curated.version] : []);
    if (versions.length === 0) {
      return { needsPublish: true, reason: `Curated source ${curated.id} has no exported versions` };
    }
    const v2Entry = v2ById.get(curated.id);
    if (!v2Entry) {
      return { needsPublish: true, reason: `Missing curated plugin ${curated.id} in live v2 index` };
    }
    const isCappedInV1 = Object.prototype.hasOwnProperty.call(legacyCaps, curated.id);
    const v1Entry = v1ById.get(curated.id);
    if (!isCappedInV1 && !v1Entry) {
      return { needsPublish: true, reason: `Missing curated plugin ${curated.id} in live Legacy v1 index` };
    }
    const stableExported = versions.filter((ver) => !isPrerelease(ver));
    if (stableExported.length > 0) {
      const highestStable = [...stableExported].sort((a, b) => compareSemver(b, a))[0];
      if (v2Entry.version !== highestStable) {
        return {
          needsPublish: true,
          reason: `Curated plugin ${curated.id} live v2 top-level version '${String(v2Entry.version)}' does not match highest exported stable '${highestStable}'`,
        };
      }
      if (!isCappedInV1 && v1Entry.version !== highestStable) {
        return {
          needsPublish: true,
          reason: `Curated plugin ${curated.id} live Legacy v1 top-level version '${String(v1Entry.version)}' does not match highest exported stable '${highestStable}'`,
        };
      }
    } else {
      const highestPre = [...versions].sort((a, b) => compareSemver(b, a))[0];
      if (compareSemver(v2Entry.version, highestPre) < 0) {
        return {
          needsPublish: true,
          reason: `Curated prerelease plugin ${curated.id} live v2 top-level version '${String(v2Entry.version)}' lags behind exported '${highestPre}'`,
        };
      }
      if (!isCappedInV1 && compareSemver(v1Entry.version, highestPre) < 0) {
        return {
          needsPublish: true,
          reason: `Curated prerelease plugin ${curated.id} live Legacy v1 top-level version '${String(v1Entry.version)}' lags behind exported '${highestPre}'`,
        };
      }
    }
    for (const ver of versions) {
      curatedVersionCount += 1;
      const tag = `${curated.id}@${ver}`;
      const expectedAsset = `${curated.id}-${ver}.agipkg`;
      if (!publishedByTag.get(tag)?.has(expectedAsset)) {
        return { needsPublish: true, reason: `Missing curated GitHub Release asset ${expectedAsset} under tag ${tag}` };
      }
      const v2Matches = (v2Entry.versions ?? []).filter((item) => item.version === ver);
      const [v2Asset] = v2Matches;
      if (v2Matches.length !== 1 || !KEY_ID_RE.test(v2Asset.signer_key_id ?? '')
          || !SHA256_RE.test(v2Asset.sha256 ?? '')
          || !v2Asset.download_url?.startsWith('https://')
          || !v2Asset.download_url.endsWith(`/${expectedAsset}`)) {
        return {
          needsPublish: true,
          reason: `Missing or invalid curated release ${curated.id}@${ver} in live v2 index`,
        };
      }
      if (!isCappedInV1) {
        const v1Matches = (v1Entry.versions ?? []).filter((item) => item.version === ver);
        if (v1Matches.length !== 1) {
          return {
            needsPublish: true,
            reason: `Missing or duplicate curated release ${curated.id}@${ver} in live Legacy v1 index`,
          };
        }
      }
    }
  }

  // Compare live v2 indexed download_urls against GitHub Releases assets and check freshness.
  const indexedUrls = new Set();
  for (const pkg of v2.packages ?? []) {
    for (const ver of pkg.versions ?? []) {
      indexedUrls.add(ver.download_url);
    }
  }

  const unindexedAssets = [];
  const staleAssets = [];
  for (const [url, meta] of publishedUrls) {
    if (!indexedUrls.has(url)) {
      unindexedAssets.push(`${meta.tag}/${meta.name}`);
      continue;
    }
    if (meta.updatedAt) {
      const updatedMs = Date.parse(meta.updatedAt);
      if (!Number.isNaN(updatedMs) && updatedMs > generatedAtMs) {
        staleAssets.push(`${meta.tag}/${meta.name} (updated ${meta.updatedAt} > index ${v2.generated_at})`);
      }
    }
  }

  const orphanedUrls = [];
  for (const url of indexedUrls) {
    if (!publishedUrls.has(url)) {
      orphanedUrls.push(url);
    }
  }

  if (unindexedAssets.length > 0) {
    return {
      needsPublish: true,
      reason: `Unindexed GitHub Release .agipkg asset(s): ${unindexedAssets.slice(0, 5).join(', ')}`,
    };
  }
  if (orphanedUrls.length > 0) {
    return {
      needsPublish: true,
      reason: `Indexed download_url(s) missing from GitHub Releases: ${orphanedUrls.slice(0, 5).join(', ')}`,
    };
  }
  if (staleAssets.length > 0) {
    return {
      needsPublish: true,
      reason: `Release asset(s) updated after live index generation: ${staleAssets.slice(0, 3).join(', ')}`,
    };
  }

  return {
    needsPublish: false,
    reason: `Zero drift: ${officialReleases.length} official plugins, ${curatedReleases.length} curated plugins (${curatedVersionCount} exported versions), ${indexedUrls.size} signed assets, and dual v1/v2 indexes verified intact (generated_at=${v2.generated_at}, signer=${v2Sig.keyId}).`,
    stats: {
      officialPlugins: officialReleases.length,
      curatedPlugins: curatedReleases.length,
      curatedVersions: curatedVersionCount,
      indexedAssets: indexedUrls.size,
      generatedAt: v2.generated_at,
      signerKeyId: v2Sig.keyId,
    },
  };
}

async function fetchBytes(url) {
  const res = await fetch(url, { redirect: 'follow', signal: AbortSignal.timeout(30000) });
  if (!res.ok) throw new Error(`HTTP ${res.status} fetching ${url}`);
  return Buffer.from(await res.arrayBuffer());
}

function fetchGitHubReleases(repo) {
  const raw = execFileSync('gh', ['api', '--paginate', '--slurp', `repos/${repo}/releases?per_page=100`], {
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  const pages = JSON.parse(raw);
  return Array.isArray(pages) ? pages.flat() : [];
}

async function runCli() {
  const { values } = parseArgs({
    options: {
      root: { type: 'string', default: process.cwd() },
      'base-url': { type: 'string', default: DEFAULT_BASE_URL },
      'github-output': { type: 'string' },
      'step-summary': { type: 'string' },
    },
  });

  const root = path.resolve(values.root);
  const baseUrl = values['base-url'].replace(/\/+$/, '');
  let result;

  try {
    const repos = parseGitReleaseSources(readFileSync(path.join(root, 'market/sources.yaml'), 'utf8'));
    const trustedKeys = loadTrustedPublisherKeys(path.join(root, 'market/trusted-publishers.json'));
    const policy = loadCompatibilityPolicy(path.join(root, 'market/host-compatibility.json'));
    const releaseStatePath = path.join(root, 'market/release-state.json');
    const releasePlanPath = path.join(root, 'market/release-plan.json');
    const releasePlan = existsSync(releasePlanPath)
      ? JSON.parse(readFileSync(releasePlanPath, 'utf8'))
      : null;
    const { officialReleases, curatedReleases } = existsSync(releaseStatePath)
      ? readPublishedReleasesFromState(root, releaseStatePath, releasePlan)
      : {
        officialReleases: readOfficialPluginManifests(path.join(root, 'plugins')),
        curatedReleases: readCuratedPluginManifests(root),
      };

    const [v1Bytes, v1SigBytes, v2Bytes, v2SigBytes] = await Promise.all([
      fetchBytes(`${baseUrl}/index.json`),
      fetchBytes(`${baseUrl}/index.json.sig`),
      fetchBytes(`${baseUrl}/v2/index.json`),
      fetchBytes(`${baseUrl}/v2/index.json.sig`),
    ]);

    const githubReleases = repos.flatMap((repo) => fetchGitHubReleases(repo));
    result = evaluateMarketDrift({
      v1Bytes,
      v1SigBytes,
      v2Bytes,
      v2SigBytes,
      trustedKeys,
      policy,
      officialReleases,
      curatedReleases,
      githubReleases,
      releasePlan,
    });
  } catch (error) {
    result = {
      needsPublish: true,
      reason: `Fail-closed preflight error: ${error?.message || String(error)}`,
    };
  }

  if (values['github-output']) {
    appendFileSync(values['github-output'], `needs_publish=${result.needsPublish ? 'true' : 'false'}\n`);
  }
  if (values['step-summary']) {
    const status = result.needsPublish ? 'full publish required' : 'no-op (verified intact)';
    appendFileSync(
      values['step-summary'],
      `### Scheduled Market Drift Preflight\n\n- Decision: \`needs_publish=${result.needsPublish}\` (${status})\n- Details: ${result.reason}\n\n`,
    );
  }
  process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  await runCli();
}
