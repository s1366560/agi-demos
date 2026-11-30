import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import tailwind from '@tailwindcss/postcss';
import postcss from 'postcss';
import { buildPackagePages } from '../../../../../sdk/memstack-plugin-sdk/buildPages.mjs';

const directory = fileURLToPath(new URL('.', import.meta.url));
const repoRoot = fileURLToPath(new URL('../../../../../', import.meta.url));
await buildPackagePages({
  root: fileURLToPath(new URL('../../', import.meta.url)),
  sourceDirectory: 'ui/signed',
  entries: {
    'agent-collab': 'GroupChatPage.tsx',
    ...Object.fromEntries(
      ['detail', 'settings', 'workspace-members', 'workspace-posts', 'workspace-tasks'].map((id) => [
        id,
        'BlackboardPage.tsx',
      ]),
    ),
    'workspace-task-detail': 'BlackboardPage.tsx',
    overview: 'OverviewWeb.tsx',
    directory: 'WebDirectoryPage.tsx',
    create: 'WebCreatePage.tsx',
  },
  plugins: [
    {
      name: 'package-tailwind',
      setup(build) {
        build.initialOptions.define = {
          ...build.initialOptions.define,
          'import.meta.env.DEV': 'false',
        };
        const require = createRequire(import.meta.url);
        build.onResolve({ filter: /^@memstack\/plugin-sdk\/page$/ }, () => ({
          path: join(repoRoot, 'sdk/memstack-plugin-sdk/src/page/index.ts'),
        }));
        build.onResolve(
          {
            filter:
              /^(react|react-dom|react-i18next|react-router-dom|i18next|@tanstack\/react-virtual|zustand|antd)(\/.*)?$/,
          },
          ({ path }) => ({ path: require.resolve(path) }),
        );
        build.onLoad(
          { filter: /(blackboard|workspace(Create|Directory|Overview))\.css$/ },
          async ({ path }) => {
            const result = await postcss([tailwind({ base: directory, optimize: true })]).process(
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
