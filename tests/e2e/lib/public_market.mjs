// Read the public index and packages only through their trusted release origins.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { checkVersions, publishedOfficialPlugins } from '../../../scripts/check-market-publication.mjs';
import { pgFixture } from './plan_pg.mjs';
import { REPO_ROOT, assertBinaryExists, createEphemeralDirs } from './env.mjs';

export function publicMarketArgs(profile, env = process.env) {
  return profile === 'cloud' && env.DEV_MARKET_FAKE_DNS === '1' ? ['--dev-market-fake-dns'] : [];
}

export function onlineProfileEnv(profile, rootDir) {
  const storage = profile === 'cloud' && process.env.AGISTACK_MINIO_FIXTURE_ENDPOINT ? pgFixture() : {};
  return { ...storage, HOME: rootDir, LLM_PROVIDER: 'local', LLM_MODEL: 'echo', AGISTACK_MODELS_DEV_OFFLINE: '1' };
}

const market = 'https://s1366560.github.io/agi-stack/index.json';
const releases = 'https://github.com/s1366560/agi-stack/releases/download/';
export const keys = join(REPO_ROOT,'market/trusted-publishers.json');
export const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');

function verify(command, file) {
  return execFileSync(assertBinaryExists('host'), ['plugin', command, file, '--trusted-keys', keys],
    {encoding:'utf8', timeout:30000}).trim();
}

async function download(url, release = false) {
  const signal = AbortSignal.timeout(60000);
  for (let attempt=1; ; attempt++) {
    try {
      return await fetchBytes(url,release,signal);
    } catch (error) {
      const transient = ['ECONNRESET','ETIMEDOUT','EAI_AGAIN','UND_ERR_SOCKET','UND_ERR_CONNECT_TIMEOUT'];
      if (attempt>=3 || signal.aborted || !transient.includes(error.cause?.code)) throw error;
      await delay(500*attempt);
    }
  }
}

async function fetchBytes(url, release, signal) {
  const options = {redirect:'error', signal};
  let response = await fetch(url,{...options, redirect:release ? 'manual' : 'error'});
  if (release && response.status === 302) {
    // GitHub signs this short-lived URL. Never log or persist it.
    const location = response.headers.get('location');
    assert.ok(location && URL.canParse(location),'Missing GitHub release location');
    const target = new URL(location);
    assert.equal(target.origin,'https://release-assets.githubusercontent.com');
    await response.body?.cancel();
    response = await fetch(target,options);
  }
  assert.equal(response.status,200,'Public market download failed');
  return Buffer.from(await response.arrayBuffer());
}

export async function verifiedIndex(dir) {
  const path = join(dir,'index.json');
  for (const suffix of ['', '.sig']) writeFileSync(path+suffix,await download(market+suffix));
  verify('index-verify',path);
  return JSON.parse(readFileSync(path,'utf8')).packages;
}

export async function verifiedPackage(dir, packages, id, version) {
  const rows = packages.filter(p=>p.id===id);
  assert.equal(rows.length,1,id+' must be unique');
  const versions = rows[0].versions.filter(v=>v.version===version);
  assert.equal(versions.length,1,id+'@'+version+' must be unique');
  const [entry] = versions;
  const filename = id+'-'+version+'.agipkg';
  assert.ok(entry.download_url===releases+encodeURIComponent(id+'@'+version)+'/'+filename,
    'unexpected GitHub release path for '+filename);
  assert.match(entry.signer_key_id,/^[0-9a-f]{32}$/);
  const bytes = await download(entry.download_url,true);
  assert.equal(sha256(bytes),entry.sha256);
  const path = join(dir,filename);
  writeFileSync(path,bytes,{flag:'wx'});
  assert.equal(verify('verify',path),
    'Verified '+id+'@'+version+' trusted publisher='+entry.signer_key_id+' sha256='+entry.sha256);
  return {id,version,path,signer:entry.signer_key_id};
}

export async function publicReleases() {
  const dirs = await createEphemeralDirs('public-index-');
  try {
    const packages = await verifiedIndex(dirs.rootDir);
    checkVersions({packages}, publishedOfficialPlugins(join(REPO_ROOT, 'plugins'), join(REPO_ROOT, 'market/release-state.json')));
    return new Map(packages.map(pkg=>[pkg.id, pkg.versions.find(v=>v.version===pkg.version)]));
  } finally {
    await dirs.cleanup();
  }
}
