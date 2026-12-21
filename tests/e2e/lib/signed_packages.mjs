// Exercise the same compiler, signer, trust check and install queue as a publisher.
// Keys live only in a new private temporary directory. Never replace a keyring.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {assertBinaryExists} from './env.mjs';
import {installLocalPluginAndWait} from './scenario_helpers.mjs';

export function packageVersion(archive) {
  return JSON.parse(execFileSync('tar', ['-xzOf', archive, 'agistack-plugin.json'], {encoding:'utf8'})).version;
}

export function signedPackages() {
  const binary = assertBinaryExists('host');
  const stage = mkdtempSync(join(tmpdir(), 'agistack-package-'));
  const key = join(stage, 'publisher.key');
  const cli = (...args) => execFileSync(binary, ['plugin', ...args], {stdio: 'pipe', timeout: 300000});
  const options = {
    profile: 'desktop', workspaceDir: join(stage,'workspace'), dataDir: join(stage,'data'),
    env: {HOME: stage, PATH: '/usr/bin:/bin', LLM_PROVIDER: 'local', LLM_MODEL: 'echo'},
  };
  for (const dir of [options.workspaceDir, options.dataDir]) mkdirSync(dir);
  cli('keygen', '--out', key);
  const publicKeys = JSON.stringify([readFileSync(join(stage,'publisher.pub'),'utf8').trim()]);
  const trusted = join(stage, 'trusted.json');
  writeFileSync(trusted, publicKeys, {flag:'wx'});
  const packs = new Map();

  function trust(dataDir, profile) {
    const dir = join(dataDir,'profiles',profile);
    mkdirSync(dir,{recursive:true});
    const file = join(dir,'trusted_publishers.json');
    if (existsSync(file)) assert.equal(readFileSync(file,'utf8'), publicKeys);
    else writeFileSync(file, publicKeys, {flag:'wx'});
    return file;
  }

  function pack(id, source = resolve('plugins', 'agistack.' + id), { prebuilt = false, cacheKey = source } = {}) {
    if (packs.has(cacheKey)) return packs.get(cacheKey);
    const out = mkdtempSync(join(stage,'build-'));
    // Source packing already performs the strict checks and builds the guest and UI.
    cli('pack',source,...(prebuilt ? ['--prebuilt'] : []),'--out-dir',out);
    const archives = readdirSync(out).filter(x => x.endsWith('.agipkg'));
    assert.equal(archives.length,1);
    const pkg = join(out,archives[0]);
    cli('sign',pkg,'--key',key);
    cli('verify',pkg,'--trusted-keys',trusted);
    packs.set(cacheKey,pkg);
    return pkg;
  }

  async function install(host, ids, auth) {
    trust(host.dataDir,host.profile);
    for (const id of ids) {
      const task = await installLocalPluginAndWait(host,pack(id),{auth,acceptRisk:false});
      assert.equal(task.status,'done',id + ' ' + (task.error || task.status));
    }
  }
  return {stage, options, cli, pack, trust, install, cleanup: () => rmSync(stage,{recursive:true,force:true})};
}
