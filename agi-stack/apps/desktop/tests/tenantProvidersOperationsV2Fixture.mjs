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

export function tenantProvidersOperationsV2Fixture(overrides = {}) {
  return Object.freeze({
    async listLlmProviders({ signal }) {
      if (signal?.aborted) throw new DOMException('Aborted', 'AbortError');
      return [];
    },
    async listLlmProviderTypes({ signal }) {
      if (signal?.aborted) throw new DOMException('Aborted', 'AbortError');
      return [];
    },
    ...overrides,
  });
}

export function createTenantProvidersHttpOperationsV2Fixture(lifecycle = []) {
  admitCatalog('builtin://memstack/desktop/tenant-providers-authority');
  const moduleV2 = loadHostModule('plugins/desktopTenantProvidersAuthorityModuleV2.ts');
  const { createDesktopTenantProvidersHttpProjectionV2 } = loadHostModule(
    'plugins/desktopTenantProvidersHttpProjectionV2.ts',
  );
  const operations = moduleV2.createDesktopTenantProvidersOperationsV2(() => ({
    async acquireServiceOperationLease(input) {
      lifecycle.push(['acquire', input]);
      return {
        status: 'accepted',
        async useService(callback) {
          return callback(Object.freeze({ bindOperation: createDesktopTenantProvidersHttpProjectionV2 }));
        },
        async release() { lifecycle.push(['release']); },
      };
    },
  }));
  return operations;
}

export function createTenantProvidersHttpClientV2Fixture(config, lifecycle = []) {
  admitCatalog('builtin://memstack/desktop/tenant-providers-authority');
  const moduleV2 = loadHostModule('plugins/desktopTenantProvidersAuthorityModuleV2.ts');
  return moduleV2.createDesktopTenantProvidersClientV2(
    createTenantProvidersHttpOperationsV2Fixture(lifecycle), config,
  );
}
