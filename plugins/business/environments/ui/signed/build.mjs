import { createRequire } from 'node:module';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import tailwind from '@tailwindcss/postcss';
import postcss from 'postcss';
import { fileURLToPath } from 'node:url';
import { buildPackagePages } from '../../../../../sdk/memstack-plugin-sdk/buildPages.mjs';

const local = (name) => fileURLToPath(new URL(name, import.meta.url));
const repoRoot = fileURLToPath(new URL('../../../../../', import.meta.url));
await buildPackagePages({
  root: local('../../'),
  sourceDirectory: 'ui/signed',
  entries: {
    'runtime-pool': 'PoolWeb.tsx',
    deployments: 'TenantDeployWeb.tsx',
    sandbox: 'ProjectSandboxPage.tsx',
    'sandbox-interaction': 'InteractionPage.tsx',
    'tenant-clusters': 'ClustersWeb.tsx',
  },
  plugins: [
    {
      name: 'cluster-runtime',
      setup(build) {
        const require = createRequire(import.meta.url);
        build.onResolve({ filter: /^@memstack\/plugin-sdk\/page$/ }, () => ({
          path: join(repoRoot, 'sdk/memstack-plugin-sdk/src/page/index.ts'),
        }));
        build.onResolve(
          { filter: /^(react|react-dom|react-i18next|i18next)(\/.*)?$/ },
          ({ path }) => ({ path: require.resolve(path) }),
        );
        build.initialOptions.define = {
          ...build.initialOptions.define,
          'import.meta.env.DEV': 'false',
          'import.meta.env.VITE_DEBUG_LOGS': 'undefined',
          'import.meta.env.VITE_ENABLE_DEBUG_LOGS': 'undefined',
        };
        build.onLoad(
          { filter: /(?:clusters-web|project-sandbox|tenant-deploy|interaction)\.css$/ },
          async ({ path }) => {
            const result = await postcss([tailwind({ base: local('.'), optimize: true })]).process(
              await readFile(path, 'utf8'),
              { from: path },
            );
            return { contents: result.css, loader: 'css' };
          },
        );
      },
    },
  ],
});
