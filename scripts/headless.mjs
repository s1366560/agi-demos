// Isolated local example. Never change the user's installed packages or keyring.
import {execFileSync} from 'node:child_process';
import {signedPackages} from '../tests/e2e/lib/signed_packages.mjs';
import {assertBinaryExists} from '../tests/e2e/lib/env.mjs';

const kit = signedPackages();
try {
  kit.trust(kit.options.dataDir,'headless');
  const packages = ['llm-router','agent-runtime'].flatMap(id=>['--plugin-package',kit.pack(id)]);
  execFileSync(assertBinaryExists('host'),[
    '--profile','headless','--data-dir',kit.options.dataDir,'--workspace',kit.options.workspaceDir,
    ...packages,'--prompt',process.argv.slice(2).join(' ') || 'Summarize workspace status',
  ],{stdio:'inherit', env:{...kit.options.env,AGISTACK_MODELS_DEV_OFFLINE:'1'}});
} finally {kit.cleanup();}
