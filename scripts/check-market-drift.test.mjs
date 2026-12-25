import assert from 'node:assert/strict';
import { generateKeyPairSync, sign as cryptoSign } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  evaluateMarketDrift,
  keyIdFromPublicKey,
  loadTrustedPublisherKeys,
  parseGitReleaseSources,
  readCuratedPluginManifests,
  readOfficialPluginManifests,
  verifyDetachedIndexSignature,
} from './check-market-drift.mjs';

const REPO_ROOT = fileURLToPath(new URL('..', import.meta.url));
const SHA_A = 'a'.repeat(64);

function makeSigner() {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  const spki = publicKey.export({ type: 'spki', format: 'der' });
  const rawPub = spki.subarray(spki.length - 32);
  const keyId = keyIdFromPublicKey(rawPub);
  const pubB64 = rawPub.toString('base64');
  const sign = (payloadBytes, createdAt = '2026-12-25T01:00:00Z') => Buffer.from(
    JSON.stringify({
      created_at_utc: createdAt,
      key_id: keyId,
      public_key_ed25519: pubB64,
      signature: cryptoSign(null, payloadBytes, privateKey).toString('base64'),
    }),
  );
  return { rawPub, keyId, pubB64, sign };
}

function makeFixture(signer, { generatedAt = '2026-12-25T01:00:00Z', assetUpdatedAt = '2026-12-25T00:30:00Z' } = {}) {
  const downloadUrl = 'https://github.com/s1366560/agi-stack/releases/download/agistack.demo%401.0.0/agistack.demo-1.0.0.agipkg';
  const pkg = {
    id: 'agistack.demo',
    version: '1.0.0',
    description: 'Demo plugin',
    versions: [{
      version: '1.0.0',
      signer_key_id: signer.keyId,
      sha256: SHA_A,
      download_url: downloadUrl,
    }],
  };
  const v1 = { version: 1, title: 'AGI Stack Official Market', generated_at: generatedAt, packages: [pkg] };
  const v2 = {
    version: 2,
    schema_version: 2,
    title: 'AGI Stack Official Market',
    generated_at: generatedAt,
    host_releases: [],
    packages: [pkg],
  };
  const v1Bytes = Buffer.from(JSON.stringify(v1));
  const v2Bytes = Buffer.from(JSON.stringify(v2));
  const policy = {
    schema_version: 1,
    host_releases: [],
    legacy_v1_caps: {},
    legacy_v1_allowed_versions: {},
    legacy_v1_upgrade_notes: {},
    package_overrides: {},
  };
  return {
    v1Bytes,
    v1SigBytes: signer.sign(v1Bytes, generatedAt),
    v2Bytes,
    v2SigBytes: signer.sign(v2Bytes, generatedAt),
    trustedKeys: new Map([[signer.keyId, signer.rawPub]]),
    policy,
    officialReleases: [{ id: 'agistack.demo', version: '1.0.0' }],
    githubReleases: [{
      tag_name: 'agistack.demo@1.0.0',
      draft: false,
      published_at: assetUpdatedAt,
      assets: [{
        name: 'agistack.demo-1.0.0.agipkg',
        browser_download_url: downloadUrl,
        updated_at: assetUpdatedAt,
      }],
    }],
  };
}

test('reads checked-in official manifests, trusted keys, and sources.yaml cleanly', () => {
  const keys = loadTrustedPublisherKeys(path.join(REPO_ROOT, 'market/trusted-publishers.json'));
  assert.equal(keys.size >= 1, true);
  assert.ok(keys.has('59bd41e38fbcfd96a988853575e5a3e8'));

  const official = readOfficialPluginManifests(path.join(REPO_ROOT, 'plugins'));
  assert.ok(official.length >= 22);
  assert.ok(official.some((p) => p.id === 'agistack.agent-runtime'));

  const repos = parseGitReleaseSources(readFileSync(path.join(REPO_ROOT, 'market/sources.yaml'), 'utf8'));
  assert.deepEqual(repos, ['s1366560/agi-stack']);

  assert.throws(
    () => parseGitReleaseSources('sources:\n  - kind: directory\n    path: ./dist\n'),
    /Unsupported source kind/,
  );
  assert.throws(
    () => parseGitReleaseSources('sources:\n  - kind: git\n    url: https://example.com/custom.json\n'),
    /Unsupported git release source URL/,
  );
});

test('evaluateMarketDrift returns needsPublish=false on zero drift and detects every drift or tamper mode', () => {
  const signer = makeSigner();
  const base = makeFixture(signer);

  // Zero-drift baseline passes cleanly.
  const ok = evaluateMarketDrift(base);
  assert.equal(ok.needsPublish, false);
  assert.equal(ok.stats.officialPlugins, 1);
  assert.equal(ok.stats.indexedAssets, 1);

  // Draft releases on GitHub are ignored cleanly just like Rust market_index.
  const withDraft = {
    ...base,
    githubReleases: [
      ...base.githubReleases,
      {
        tag_name: 'agistack.demo@2.0.0',
        draft: true,
        assets: [{ name: 'agistack.demo-2.0.0.agipkg', browser_download_url: 'https://github.com/s1366560/agi-stack/releases/download/draft/a.agipkg' }],
      },
    ],
  };
  assert.equal(evaluateMarketDrift(withDraft).needsPublish, false);

  // Tampered payload fails cryptographic signature verification (fail-closed throw).
  assert.throws(
    () => verifyDetachedIndexSignature(Buffer.from(`${base.v2Bytes.toString('utf8')} `), base.v2SigBytes, base.trustedKeys),
    /Ed25519 signature verification failed/,
  );

  // Untrusted signer fails verification.
  const rogue = makeSigner();
  assert.throws(
    () => verifyDetachedIndexSignature(base.v2Bytes, rogue.sign(base.v2Bytes), base.trustedKeys),
    /Untrusted market index signer/,
  );

  // Dual-index signer mismatch triggers full publish.
  const secondTrusted = makeSigner();
  const bothTrusted = new Map([[signer.keyId, signer.rawPub], [secondTrusted.keyId, secondTrusted.rawPub]]);
  const mismatchedSigner = evaluateMarketDrift({
    ...base,
    trustedKeys: bothTrusted,
    v2SigBytes: secondTrusted.sign(base.v2Bytes),
  });
  assert.equal(mismatchedSigner.needsPublish, true);
  assert.match(mismatchedSigner.reason, /Dual-index signer mismatch/);

  // Missing GitHub Release asset for an official plugin triggers publish.
  const missingGh = evaluateMarketDrift({ ...base, githubReleases: [] });
  assert.equal(missingGh.needsPublish, true);
  assert.match(missingGh.reason, /Missing GitHub Release asset/);

  // New unindexed release asset on GitHub triggers publish.
  const extraGh = evaluateMarketDrift({
    ...base,
    githubReleases: [
      ...base.githubReleases,
      {
        tag_name: 'agistack.demo@1.0.1',
        draft: false,
        published_at: '2026-12-25T00:45:00Z',
        assets: [{
          name: 'agistack.demo-1.0.1.agipkg',
          browser_download_url: 'https://github.com/s1366560/agi-stack/releases/download/agistack.demo%401.0.1/agistack.demo-1.0.1.agipkg',
          updated_at: '2026-12-25T00:45:00Z',
        }],
      },
    ],
  });
  assert.equal(extraGh.needsPublish, true);
  assert.match(extraGh.reason, /Unindexed GitHub Release/);

  // Asset updated AFTER v2.generated_at triggers publish.
  const stale = evaluateMarketDrift(makeFixture(signer, {
    generatedAt: '2026-12-25T01:00:00Z',
    assetUpdatedAt: '2026-12-25T01:05:00Z',
  }));
  assert.equal(stale.needsPublish, true);
  assert.match(stale.reason, /updated after live index generation/);

  // Checked-in official version bumped ahead of live index fails checkDualIndexPublication.
  assert.throws(
    () => evaluateMarketDrift({
      ...base,
      officialReleases: [{ id: 'agistack.demo', version: '1.0.1' }],
    }),
    /Missing or conflicting signed releases/,
  );
});

test('readCuratedPluginManifests parses all 4 repo curated sources (7 exported versions) and fails closed on catalog drift or parser mismatch', (t) => {
  const curated = readCuratedPluginManifests(REPO_ROOT);
  assert.equal(curated.length, 4);
  const byId = new Map(curated.map((c) => [c.id, c]));
  assert.deepEqual(byId.get('agistack-plugin-json-tools')?.exportedVersions, ['2.0.0', '2.0.1']);
  assert.deepEqual(byId.get('agistack-plugin-text-metrics')?.exportedVersions, ['2.0.0', '2.0.1']);
  assert.deepEqual(byId.get('agistack-plugin-release-pack')?.exportedVersions, ['2.0.0', '2.0.1']);
  assert.deepEqual(byId.get('agistack-plugin-nextgen-preview')?.exportedVersions, ['9.0.0-alpha.1']);
  for (const entry of curated) {
    assert.deepEqual(entry.versionParityErrors, []);
  }

  const stage = mkdtempSync(path.join(tmpdir(), 'market-drift-curated-'));
  t.after(() => rmSync(stage, { recursive: true, force: true }));

  // Missing builtin_catalog.rs fails closed.
  assert.throws(() => readCuratedPluginManifests(stage), /builtin_catalog\.rs/);

  // Declared function count mismatch (e.g. refactored catalog entry that regex missed) fails closed.
  mkdirSync(path.join(stage, 'crates/plugins/src'), { recursive: true });
  mkdirSync(path.join(stage, 'crates/plugins/examples'), { recursive: true });
  writeFileSync(
    path.join(stage, 'crates/plugins/src/builtin_catalog.rs'),
    `pub fn official_curated_plugins() -> Vec<CuratedPluginEntry> {
  vec![a_plugin(), b_plugin()]
}
fn a_plugin() -> CuratedPluginEntry {
  let manifest_json = json!({ "id": "agistack-plugin-a", "version": "2.0.0" });
  CuratedPluginEntry {
    id: "agistack-plugin-a".into(),
    version: "2.0.0".into(),
    name: "A".into(),
    kind: PluginRuntimeKind::WasmJs,
  }
}
`,
  );
  assert.throws(() => readCuratedPluginManifests(stage), /declared 2.*parsed 1|mismatch/i);

  // manifest_json version mismatch against CuratedPluginEntry.version fails closed.
  writeFileSync(
    path.join(stage, 'crates/plugins/src/builtin_catalog.rs'),
    `pub fn official_curated_plugins() -> Vec<CuratedPluginEntry> {
  vec![a_plugin()]
}
fn a_plugin() -> CuratedPluginEntry {
  let manifest_json = json!({ "id": "agistack-plugin-a", "version": "2.0.2" });
  CuratedPluginEntry {
    id: "agistack-plugin-a".into(),
    version: "2.0.0".into(),
    name: "A".into(),
    kind: PluginRuntimeKind::WasmJs,
  }
}
`,
  );
  assert.throws(() => readCuratedPluginManifests(stage), /manifest_json version '2\.0\.2' mismatches/);

  // Custom clone target in export_curated.rs is picked up automatically.
  writeFileSync(
    path.join(stage, 'crates/plugins/src/builtin_catalog.rs'),
    `pub fn official_curated_plugins() -> Vec<CuratedPluginEntry> {
  vec![a_plugin()]
}
fn a_plugin() -> CuratedPluginEntry {
  let manifest_json = json!({ "id": "agistack-plugin-a", "version": "2.0.0" });
  CuratedPluginEntry {
    id: "agistack-plugin-a".into(),
    version: "2.0.0".into(),
    name: "A".into(),
    kind: PluginRuntimeKind::WasmJs,
  }
}
`,
  );
  writeFileSync(
    path.join(stage, 'crates/plugins/examples/export_curated.rs'),
    `if entry.version == "2.0.0" {
  let mut patch = entry.clone();
  patch.version = "2.0.2".into();
}`,
  );
  const customCloned = readCuratedPluginManifests(stage);
  assert.deepEqual(customCloned[0].exportedVersions, ['2.0.0', '2.0.2']);
});

test('evaluateMarketDrift verifies curated 4-source multi-version and prerelease parity and catches source version drift', () => {
  const signer = makeSigner();
  const generatedAt = '2026-12-25T01:00:00Z';
  const assetUpdatedAt = '2026-12-25T00:30:00Z';
  const assetUrl = (id, ver) =>
    `https://github.com/s1366560/agi-stack/releases/download/${encodeURIComponent(`${id}@${ver}`)}/${id}-${ver}.agipkg`;
  const mkVer = (id, ver) => ({
    version: ver,
    signer_key_id: signer.keyId,
    sha256: SHA_A,
    download_url: assetUrl(id, ver),
  });
  const mkGh = (id, ver) => ({
    tag_name: `${id}@${ver}`,
    draft: false,
    published_at: assetUpdatedAt,
    assets: [{ name: `${id}-${ver}.agipkg`, browser_download_url: assetUrl(id, ver), updated_at: assetUpdatedAt }],
  });

  const packages = [
    { id: 'agistack.demo', version: '1.0.0', description: 'Official demo', versions: [mkVer('agistack.demo', '1.0.0')] },
    {
      id: 'agistack-plugin-json-tools',
      version: '2.0.1',
      description: 'Curated JSON Tools',
      versions: [mkVer('agistack-plugin-json-tools', '2.0.1'), mkVer('agistack-plugin-json-tools', '2.0.0')],
    },
    {
      id: 'agistack-plugin-nextgen-preview',
      version: '9.0.0-alpha.1',
      description: 'Curated preview',
      versions: [mkVer('agistack-plugin-nextgen-preview', '9.0.0-alpha.1')],
    },
  ];
  const makeEnv = (pkgs = packages, ghRels = null) => {
    const v1Bytes = Buffer.from(JSON.stringify({ version: 1, title: 'AGI Stack Official Market', generated_at: generatedAt, packages: pkgs }));
    const v2Bytes = Buffer.from(JSON.stringify({
      version: 2,
      schema_version: 2,
      title: 'AGI Stack Official Market',
      generated_at: generatedAt,
      host_releases: [],
      packages: pkgs,
    }));
    return {
      v1Bytes,
      v1SigBytes: signer.sign(v1Bytes, generatedAt),
      v2Bytes,
      v2SigBytes: signer.sign(v2Bytes, generatedAt),
      trustedKeys: new Map([[signer.keyId, signer.rawPub]]),
      policy: {
        schema_version: 1,
        host_releases: [],
        legacy_v1_caps: {},
        legacy_v1_allowed_versions: {},
        legacy_v1_upgrade_notes: {},
        package_overrides: {},
      },
      officialReleases: [{ id: 'agistack.demo', version: '1.0.0' }],
      curatedReleases: [
        { id: 'agistack-plugin-json-tools', version: '2.0.0', exportedVersions: ['2.0.0', '2.0.1'], versionParityErrors: [] },
        { id: 'agistack-plugin-nextgen-preview', version: '9.0.0-alpha.1', exportedVersions: ['9.0.0-alpha.1'], versionParityErrors: [] },
      ],
      githubReleases: ghRels ?? [
        mkGh('agistack.demo', '1.0.0'),
        mkGh('agistack-plugin-json-tools', '2.0.0'),
        mkGh('agistack-plugin-json-tools', '2.0.1'),
        mkGh('agistack-plugin-nextgen-preview', '9.0.0-alpha.1'),
      ],
    };
  };

  // Positive: official + multi-version curated + prerelease curated all intact -> zero drift.
  const ok = evaluateMarketDrift(makeEnv());
  assert.equal(ok.needsPublish, false);
  assert.equal(ok.stats.officialPlugins, 1);
  assert.equal(ok.stats.curatedPlugins, 2);
  assert.equal(ok.stats.curatedVersions, 3);

  // P3 regression 1: curated source bumped 2.0.0 -> 2.0.2 ahead of GitHub Releases and live indexes -> MUST trigger publish!
  const bumpedCurated = evaluateMarketDrift({
    ...makeEnv(),
    curatedReleases: [
      { id: 'agistack-plugin-json-tools', version: '2.0.2', exportedVersions: ['2.0.2'], versionParityErrors: [] },
      { id: 'agistack-plugin-nextgen-preview', version: '9.0.0-alpha.1', exportedVersions: ['9.0.0-alpha.1'], versionParityErrors: [] },
    ],
  });
  assert.equal(bumpedCurated.needsPublish, true);
  assert.match(bumpedCurated.reason, /agistack-plugin-json-tools@2\.0\.2|curated/i);

  // P3 regression 2: curated prerelease source bumped 9.0.0-alpha.1 -> 9.0.0-alpha.2 -> MUST trigger publish!
  const bumpedPre = evaluateMarketDrift({
    ...makeEnv(),
    curatedReleases: [
      { id: 'agistack-plugin-json-tools', version: '2.0.0', exportedVersions: ['2.0.0', '2.0.1'], versionParityErrors: [] },
      { id: 'agistack-plugin-nextgen-preview', version: '9.0.0-alpha.2', exportedVersions: ['9.0.0-alpha.2'], versionParityErrors: [] },
    ],
  });
  assert.equal(bumpedPre.needsPublish, true);
  assert.match(bumpedPre.reason, /agistack-plugin-nextgen-preview@9\.0\.0-alpha\.2|curated/i);

  // P3 regression 3: live v2 top-level stable version lags behind highest exported curated stable (2.0.0 vs 2.0.1) -> MUST trigger publish!
  const staleTopPkgs = structuredClone(packages);
  staleTopPkgs[1].version = '2.0.0';
  const staleTop = evaluateMarketDrift(makeEnv(staleTopPkgs));
  assert.equal(staleTop.needsPublish, true);
  assert.match(staleTop.reason, /agistack-plugin-json-tools.*2\.0\.1/i);

  // P3 regression 4: curated versionParityErrors fails closed.
  const parityErr = evaluateMarketDrift({
    ...makeEnv(),
    curatedReleases: [
      { id: 'agistack-plugin-json-tools', version: '2.0.0', exportedVersions: ['2.0.0', '2.0.1'], versionParityErrors: ['manifest_json mismatch'] },
    ],
  });
  assert.equal(parityErr.needsPublish, true);
  assert.match(parityErr.reason, /manifest_json mismatch/);
});
