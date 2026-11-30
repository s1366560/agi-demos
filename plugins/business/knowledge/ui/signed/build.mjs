import { resolve, join } from 'node:path';
import { createRequire } from 'node:module';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import tailwind from '@tailwindcss/postcss';
import postcss from 'postcss';
import { buildPackagePages } from '../../../../../sdk/memstack-plugin-sdk/buildPages.mjs';

const directory = fileURLToPath(new URL('.', import.meta.url));
const repoRoot = fileURLToPath(new URL('../../../../../', import.meta.url));
const packageTheme = await readFile(resolve(directory, 'packageTheme.css'), 'utf8');

await buildPackagePages({
  root: fileURLToPath(new URL('../../', import.meta.url)),
  sourceDirectory: 'ui/signed',
  contribution: 'workers/graph_projection/contributions.json',
  entries: {
    'project-search': 'SearchPage.tsx',
    graph: 'GraphPage.tsx',
    memories: 'MemoriesPage.tsx',
    'memory-editor': 'MemoriesPage.tsx',
    'desktop-memory-editor': 'MemoriesPage.tsx',
    'memory-detail': 'MemoriesPage.tsx',
    entities: 'EntitiesPage.tsx',
    communities: 'CommunitiesPage.tsx',
  },
  plugins: [
    {
      name: 'package-tailwind',
      setup(build) {
        const require = createRequire(import.meta.url);
        build.onResolve({ filter: /^@memstack\/plugin-sdk\/page$/ }, () => ({
          path: join(repoRoot, 'sdk/memstack-plugin-sdk/src/page/index.ts'),
        }));
        build.onResolve(
          { filter: /^(react|react-dom|react-i18next|react-router-dom|i18next)(\/.*)?$/ },
          ({ path }) => ({ path: require.resolve(path) }),
        );
        build.onLoad({ filter: /(entities|memories|graph-web|search-page)\.css$/ }, async ({ path }) => {
          const stylesheet = await readFile(path, 'utf8');
          const result = await postcss([tailwind({ base: directory, optimize: true })]).process(
            path.endsWith('search-page.css') ? stylesheet + '\n' + packageTheme : stylesheet,
            { from: path },
          );
          return { contents: result.css, loader: 'css' };
        });
      },
    },
  ],
});
