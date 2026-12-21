// Run from the CLI using either an SDK checkout or project-local SDK packages.
import { existsSync } from 'node:fs';
import { readdir, readFile, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { pathToFileURL } from 'node:url';

const [dir, stage, part, sdk, pluginId, version, imports] = process.argv.slice(1);
const root = join(dir, part);
const parent = pathToFileURL(join(root, 'package.json')).href;
const local = path => join(sdk, 'packages', path);

async function compileBackend() {
  const builder = sdk ? pathToFileURL(local('plugin-sdk/build.mjs')).href
    : import.meta.resolve('@agistack/plugin-sdk/build', parent);
  const { buildPlugin } = await import(builder);
  await buildPlugin(dir, stage, { sdkEntry: sdk ? local('plugin-sdk/src/index.ts') : undefined });
}

function checkTypes(entry) {
  const from = sdk ? local('plugin-ui-sdk/package.json') : join(root, 'package.json');
  const ts = createRequire(from)('typescript');
  const program = ts.createProgram([entry], {
    module: ts.ModuleKind.ESNext, moduleResolution: ts.ModuleResolutionKind.Bundler,
    target: ts.ScriptTarget.ES2022, jsx: ts.JsxEmit.ReactJSX, types: [],
    strict: true, noEmit: true, skipLibCheck: true,
    paths: sdk ? {
      '@agistack/plugin-ui-sdk': [local('plugin-ui-sdk/src/index.ts')],
      '@agistack/ui-primitives': [local('ui-primitives/src/index.ts')],
      '@agistack/plugin-contracts': [local('plugin-contracts/src/index.ts')],
      'react': [local('plugin-ui-sdk/node_modules/@types/react/index.d.ts')],
      'react/*': [local('plugin-ui-sdk/node_modules/@types/react/*')],
      'react-dom': [local('plugin-ui-sdk/node_modules/@types/react-dom/index.d.ts')],
    } : undefined,
  });
  const diagnostics = ts.getPreEmitDiagnostics(program);
  if (diagnostics.length) {
    throw new Error(ts.formatDiagnostics(diagnostics, {
      getCanonicalFileName: name => name, getCurrentDirectory: process.cwd, getNewLine: () => '\n',
    }));
  }
}

// Vite emits stage-relative paths. Strip both absolute host paths and temporary
// build-directory names from maps before signing the artifact.
async function normalizeMaps(output) {
  for (const file of await readdir(output, { recursive: true })) {
    if (!file.endsWith('.map')) continue;
    const path = join(output, file);
    const map = JSON.parse(await readFile(path, 'utf8'));
    map.sourceRoot = 'agistack-plugin://' + pluginId + '@' + version + '/';
    map.sources = map.sources.map(source => {
      const absolute = resolve(dirname(path), source);
      const name = relative(dir, absolute).split(sep).join('/');
      if (!name.startsWith('../')) return name;
      const pkg = name.split('/node_modules/').at(-1);
      if (pkg === name) throw new Error('Source outside plugin root');
      return 'node_modules/' + pkg;
    });
    await writeFile(path, JSON.stringify(map));
  }
}

async function compileUi() {
  const bundler = sdk ? pathToFileURL(local('plugin-bundler/src/index.mjs')).href
    : import.meta.resolve('@agistack/plugin-bundler', parent);
  const { pluginPreset } = await import(bundler);
  const { build } = await import(import.meta.resolve('vite', bundler));
  const outDir = join(stage, 'ui');
  const entry = existsSync(join(root, 'src/index.tsx'))
    ? 'src/index.tsx'
    : existsSync(join(root, 'src/index.ts'))
      ? 'src/index.ts'
      : existsSync(join(root, 'src/client.tsx'))
        ? 'src/client.tsx'
        : 'src/index.ts';
  const preset = pluginPreset({ pluginId, root, entry, outDir, externalImports: JSON.parse(imports) });
  checkTypes(preset.build.rollupOptions.input);
  await build({ ...preset, configFile: false, envFile: false, logLevel: 'error' });
  await normalizeMaps(outDir);
}

try {
  if (part === 'backend') await compileBackend();
  else await compileUi();
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
