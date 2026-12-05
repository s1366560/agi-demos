import { createRequire } from 'node:module';
import { loadHostModule } from './transpileHostModule.mjs';
const require = createRequire(import.meta.url);
const { PLUGIN_MODULE_CATALOG_V2 } = require('@agistack/plugin-runtime');

function admitCatalog(moduleRef) {
  const modules = PLUGIN_MODULE_CATALOG_V2.modules;
  if (!modules.some((item) => item.module_ref === moduleRef)) {
    modules.push({ module_ref: moduleRef, contract_digest: 'desktop-test-digest' });
  }
}

export function createProjectSandboxUploadHttpOperationsV2Fixture(lifecycle = []) {
  admitCatalog('builtin://memstack/desktop/project-sandbox-upload-authority');
  const moduleV2 = loadHostModule('plugins/desktopProjectSandboxUploadAuthorityModuleV2.ts');
  const { createDesktopProjectSandboxUploadHttpProjectionV2 } = loadHostModule(
    'plugins/desktopProjectSandboxUploadHttpProjectionV2.ts',
  );
  const operations = moduleV2.createDesktopProjectSandboxUploadOperationsV2(() => ({
    async acquireServiceOperationLease(input) {
      lifecycle.push(['acquire', input]);
      return {
        status: 'accepted',
        async useService(callback) {
          return callback(Object.freeze({ bindOperation: createDesktopProjectSandboxUploadHttpProjectionV2 }));
        },
        async release() { lifecycle.push(['release']); },
      };
    },
  }));
  return operations;
}

export function createProjectSandboxUploadHttpClientV2Fixture(config, lifecycle = []) {
  admitCatalog('builtin://memstack/desktop/project-sandbox-upload-authority');
  const moduleV2 = loadHostModule('plugins/desktopProjectSandboxUploadAuthorityModuleV2.ts');
  return moduleV2.createDesktopProjectSandboxUploadClientV2(
    createProjectSandboxUploadHttpOperationsV2Fixture(lifecycle), config,
  );
}
