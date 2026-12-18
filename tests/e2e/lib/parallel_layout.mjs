import assert from 'node:assert/strict';
import { cpSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { REPO_ROOT } from './env.mjs';

// Copy the real plugin, changing the guide's opening behavior only in the
// second test artifact. No host rebuild or package source edits between runs.
export function floatingLayout(kit) {
  const source = join(REPO_ROOT,'plugins/agistack.rightbar');
  const dir = join(kit.stage,'floating-layout');
  mkdirSync(join(dir,'ui'),{recursive:true});
  for (const part of ['locale','ui/src']) cpSync(join(source,part),join(dir,part),{recursive:true});
  symlinkSync(join(source,'ui/node_modules'),join(dir,'ui/node_modules'),'dir');
  const manifest = readFileSync(join(source,'agistack-plugin.toml'),'utf8');
  writeFileSync(join(dir,'agistack-plugin.toml'),manifest.replace(
    /^(version = "\d+\.\d+\.)(\d+)"/m, (_,prefix,patch)=>prefix+(Number(patch)+1)+'"'));
  const model = join(dir,'ui/src/model.ts');
  const before = readFileSync(model,'utf8');
  const after = before.replace(": entry.default_location;",
    ": entry.locations.includes('float') ? 'float' : entry.default_location;");
  assert.notEqual(before,after);
  writeFileSync(model,after);
  return kit.pack('rightbar',dir);
}
