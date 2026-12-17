// Build matching first-boot archives for a new, isolated development profile.
// No signing key, existing trust store or persistent user profile is reused.
import {copyFileSync, mkdirSync, mkdtempSync, rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {basename, join} from 'node:path';
import {signedPackages} from '../tests/e2e/lib/signed_packages.mjs';

const kit = signedPackages();
const dir = mkdtempSync(join(tmpdir(),'agistack-seeds-'));
try {
  const dataDir = join(dir,'data');
  const seedDir = join(dir,'archives');
  mkdirSync(seedDir);
  // The profiles select which archives to install. Keep the optional panel
  // providers available offline under the same temporary signing key.
  const plugins = ['llm-router','agent-runtime','tools-workspace','rightbar','dev-workspace','deliverables','plan-todo'];
  for (const id of plugins) {
    const archive = kit.pack(id);
    copyFileSync(archive,join(seedDir,basename(archive)));
  }
  for (const profile of ['cloud','desktop','headless','acp']) kit.trust(dataDir,profile);
  console.log('Created isolated development profiles and',plugins.length,'signed plugins in',dir);
  const quote = value => "'" + value.replaceAll("'", "'\\''") + "'";
  console.log('export AGISTACK_SEED_PLUGINS_DIR=' + quote(seedDir));
  console.log('export AGISTACK_DATA_DIR=' + quote(dataDir));
  console.log('make dev DEV_HOST_ARGS=\'--data-dir "$(AGISTACK_DATA_DIR)"\'');
  console.log('make dev-desktop');
} catch (error) {
  rmSync(dir,{recursive:true,force:true});
  throw error;
} finally {
  kit.cleanup();
}
