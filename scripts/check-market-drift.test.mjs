import assert from 'node:assert/strict';
import { generateKeyPairSync, sign as cryptoSign } from 'node:crypto';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  evaluateMarketDrift,
  keyIdFromPublicKey,
  loadTrustedPublisherKeys,
  parseGitReleaseSources,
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
