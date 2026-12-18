// Pack a temporary target variant via the same checks and signer as a release.
import {cpSync, mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {REPO_ROOT} from './env.mjs';

export function packageProgram(kit, id, version, script, edit = text => text) {
  const os = {darwin:'macos', win32:'windows'}[process.platform] ?? process.platform;
  const arch = {arm64:'aarch64', x64:'x86_64'}[process.arch] ?? process.arch;
  const source = join(kit.stage, id + '-' + version);
  cpSync(join(REPO_ROOT, 'plugins', 'agistack.' + id), source, {recursive:true});
  const manifest = join(source,'agistack-plugin.toml');
  const updated = readFileSync(manifest,'utf8').replace(/^version = ".*"$/m, 'version = "' + version + '"');
  writeFileSync(manifest, edit(updated));
  if (script !== null) {
    const target = join(source, 'programs', os + '-' + arch);
    mkdirSync(target,{recursive:true});
    writeFileSync(join(target,'agistack-' + id + '-mcp'), script, {mode:0o700});
  }
  return kit.pack(id,source);
}
