import { createRequire } from 'node:module';
import { join } from 'node:path';
import { assertBinaryExists, REPO_ROOT } from '../lib/env.mjs';

const desktop = join(REPO_ROOT, 'apps/desktop');
const { _electron } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');

export function launchDesktop(kit) {
  const { workspaceDir, dataDir } = kit.options;
  const { PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot } = process.env;
  return _electron.launch({
    executablePath: createRequire(join(desktop, 'package.json'))('electron'),
    args: [join(desktop, 'dist/main.js'), '--user-data-dir=' + join(kit.stage, 'profile')],
    cwd: workspaceDir,
    env: {
      ...kit.options.env,
      PATH,
      TMPDIR,
      LANG,
      DISPLAY,
      XAUTHORITY,
      SystemRoot,
      ZDOTDIR: kit.stage,
      AGISTACK_WORKSPACE: workspaceDir,
      AGISTACK_ALLOWED_WORKSPACE_ROOTS: workspaceDir,
      AGISTACK_DATA_DIR: dataDir,
      AGISTACK_HOST_BIN: assertBinaryExists('host'),
      AGISTACK_WEB_DIST: process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT, 'apps/web/dist'),
      AGISTACK_MODELS_DEV_OFFLINE: '1',
    },
  });
}
