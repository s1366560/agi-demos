// Run before publishing any release and again before uploading the Pages artifact.
import { execFileSync } from 'node:child_process';
import { readFileSync, readdirSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

export function checkSigningKeys(env) {
  if (env.PUBLISH === 'false') return;
  if (env.PUBLISH !== 'true') throw new Error('Expected an explicit PUBLISH mode');
  if (env.HAS_PACKAGE_KEY !== 'true') throw new Error('Official releases require PLUGIN_SIGNING_KEY_B64');
  if (env.HAS_INDEX_KEY !== 'true') throw new Error('Official indexes require MARKET_SIGNING_KEY_B64');
}

export function officialPlugins(plugins) {
  // Resolve the SDK's TOML parser using the same dependency as the JS plugin build.
  const { parse } = createRequire(new URL('../packages/plugin-sdk/package.json', import.meta.url))('smol-toml');
  const sources = readdirSync(plugins).filter(name => name.startsWith('agistack.'));
  if (!sources.length) throw new Error('No official plugin sources found');
  return sources.map(name => {
    const path = join(plugins, name, 'agistack-plugin.toml');
    const { id, version } = parse(readFileSync(path, 'utf8'));
    if (id !== name || typeof version !== 'string' || !version) throw new Error(`Invalid identity in ${path}`);
    return { id, version };
  });
}

export function checkVersions(index, releases) {
  const failures = [];
  for (const { id, version } of releases) {
    const entries = index.packages.filter(pkg => pkg.id === id);
    const [entry] = entries;
    const versions = entry?.versions?.filter(item => item.version === version) ?? [];
    const [asset] = versions;
    // The market deliberately prefers the latest stable version over prereleases.
    if (entries.length !== 1 || (!version.includes('-') && entry.version !== version)
        || versions.length !== 1 || !/^[a-f0-9]{32}$/.test(asset.signer_key_id)
        || !/^[a-f0-9]{64}$/.test(asset.sha256) || !asset.download_url?.startsWith('https://')
        || !asset.download_url.endsWith(`/${id}-${version}.agipkg`)) {
      failures.push(`${id}@${version}`);
    }
  }
  if (failures.length) throw new Error(`Missing or conflicting signed releases in market index: ${failures.join(', ')}`);
}

export function verifyPublication({ host, index, keys, plugins }) {
  execFileSync(host, ['plugin', 'index-verify', index, '--trusted-keys', keys], { stdio: 'pipe' });
  checkVersions(JSON.parse(readFileSync(index, 'utf8')), officialPlugins(plugins));
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  switch (process.argv[2]) {
    case 'keys':
      checkSigningKeys(process.env);
      break;
    case 'verify':
      verifyPublication({
        host: './target/debug/agistack-host', index: 'site/index.json',
        keys: 'market/trusted-publishers.json', plugins: 'plugins',
      });
      break;
    default:
      throw new Error('Expected keys or verify');
  }
}
