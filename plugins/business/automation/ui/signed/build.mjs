import { createRequire } from 'node:module';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import tailwind from '@tailwindcss/postcss';
import postcss from 'postcss';
import { buildPackagePages } from '../../../../../sdk/memstack-plugin-sdk/buildPages.mjs';

const directory = fileURLToPath(new URL('.', import.meta.url));
const repoRoot = fileURLToPath(new URL('../../../../../', import.meta.url));
await buildPackagePages({
  root: fileURLToPath(new URL('../../', import.meta.url)),
  sourceDirectory: 'ui/signed',
  contribution: 'contributions.json',
  entries: {
    events: 'TenantActivityWeb.tsx',
    schedules: 'CronJobsPage.tsx',
    'workflow-patterns': 'WorkflowPatternsPage.tsx',
    playbooks: 'PlaybooksWeb.tsx',
  },
  plugins: [
    {
      name: 'package-tailwind',
      setup(build) {
        build.initialOptions.define = {
          ...build.initialOptions.define,
          'import.meta.env.DEV': 'false',
          'import.meta.env.VITE_ENABLE_DEBUG_LOGS': 'undefined',
          'import.meta.env.VITE_DEBUG_LOGS': 'undefined',
        };
        const require = createRequire(import.meta.url);
        build.onResolve({ filter: /^@memstack\/plugin-sdk\/page$/ }, () => ({
          path: join(repoRoot, 'sdk/memstack-plugin-sdk/src/page/index.ts'),
        }));
        build.onResolve(
          { filter: /^(react|react-dom|react-router-dom|react-i18next|i18next|antd)(\/.*)?$/ },
          ({ path }) => ({ path: require.resolve(path) }),
        );
        build.onLoad({ filter: /\.css$/ }, async ({ path }) => {
          const result = await postcss([tailwind({ base: directory, optimize: true })]).process(
            await readFile(path, 'utf8'),
            { from: path },
          );
          return { contents: result.css, loader: 'css' };
        });
      },
    },
  ],
});
