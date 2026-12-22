// Exercise the same compiler, signer, trust check and install queue as a publisher.
// Keys live only in a new private temporary directory. Never replace a keyring.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {
  copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync,
  readdirSync, renameSync, rmSync, writeFileSync,
} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {assertBinaryExists, REPO_ROOT} from './env.mjs';
import {installLocalPluginAndWait} from './scenario_helpers.mjs';

export function packageVersion(archive) {
  return JSON.parse(execFileSync('tar', ['-xzOf', archive, 'agistack-plugin.json'], {encoding:'utf8'})).version;
}

function hostCli() {
  const binary = assertBinaryExists('host');
  return (...args) => execFileSync(binary, ['plugin', ...args], {stdio: 'pipe', timeout: 300000});
}

function archiveName(dir) {
  const archives = readdirSync(dir).filter(x => x.endsWith('.agipkg'));
  assert.equal(archives.length, 1);
  return archives[0];
}

// One empty directory per CI job. Concurrent misses may build in parallel,
// but readers can only see a complete, unsigned package from one publisher.
function copyUnsigned(cache, id, out, build) {
  const ready = join(cache, id);
  if (!existsSync(ready)) {
    const pending = mkdtempSync(join(cache, '.build-'));
    try {
      build(pending);
      archiveName(pending);
      try {
        renameSync(pending, ready);
      } catch (error) {
        if (!['EEXIST', 'ENOTEMPTY'].includes(error.code)) throw error;
      }
    } finally {
      rmSync(pending, {recursive:true, force:true});
    }
  }
  const name = archiveName(ready);
  copyFileSync(join(ready, name), join(out, name));
}

export function signedPackages({cli = hostCli(), unsignedCache = process.env.AGISTACK_E2E_UNSIGNED_CACHE} = {}) {
  const stage = mkdtempSync(join(tmpdir(), 'agistack-package-'));
  // Upgrade fixtures compile outside the checkout. Let rustup find the same
  // pinned compiler and wasm target when Cargo runs in the staged backend.
  copyFileSync(join(REPO_ROOT, 'rust-toolchain.toml'), join(stage, 'rust-toolchain.toml'));
  const key = join(stage, 'publisher.key');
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

  function pack(id, source = resolve('plugins', 'agistack.' + id), {
    prebuilt = false, cacheKey = prebuilt ? 'prebuilt:' + source : source,
  } = {}) {
    if (packs.has(cacheKey)) return packs.get(cacheKey);
    const out = mkdtempSync(join(stage,'build-'));
    // Source packing already performs strict validation. Only pack(id)
    // uses the immutable checkout. Upgrade fixtures pass a path or options.
    const build = dir => cli('pack',source,...(prebuilt ? ['--prebuilt'] : []),'--out-dir',dir);
    if (unsignedCache && arguments.length === 1 && /^[a-z0-9]+(-[a-z0-9]+)*$/.test(id)
        && source === join(REPO_ROOT, 'plugins', 'agistack.' + id)
        && existsSync(join(source, 'agistack-plugin.toml'))) {
      copyUnsigned(unsignedCache, id, out, build);
    } else {
      build(out);
    }
    const pkg = join(out, archiveName(out));
    cli('sign',pkg,'--key',key);
    cli('verify',pkg,'--trusted-keys',trusted);
    packs.set(cacheKey,pkg);
    return pkg;
  }

  async function install(host, ids, auth, {notifications = []} = {}) {
    trust(host.dataDir,host.profile);
    for (const id of ids) {
      const spec = pack(id);
      const approval = notifications.includes(id)
        ? await host.json('POST','/api/v1/plugins/inspect',{auth,json:{spec}})
        : undefined;
      if (approval) {
        assert.equal(approval.id,'agistack.' + id);
        assert.match(approval.package_sha256,/^[a-f0-9]{64}$/);
      }
      const task = await installLocalPluginAndWait(host,spec,{auth,acceptRisk:false,
        notificationApproval:approval?.package_sha256});
      assert.equal(task.status,'done',id + ' ' + (task.error || task.status));
    }
  }
  return {stage, options, cli, pack, trust, install, cleanup: () => rmSync(stage,{recursive:true,force:true})};
}
