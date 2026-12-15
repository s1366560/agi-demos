import { existsSync, realpathSync } from 'node:fs';
import path from 'node:path';
import colors from 'color-name';
import postcss from 'postcss';
import parseValue from 'postcss-value-parser';
import { sharedModules } from './shared.mjs';
export { sharedModules };

const validId = /^[a-z0-9][a-z0-9._-]{0,127}$/;
const bundledReact = /\/node_modules\/(?:react|react-dom)\//;
const colorFunctions = /^(?:rgba?|hsla?|hwb|oklch|oklab|lab|lch|color|device-cmyk)$/i;

function scopedCss(pluginId) {
  return {
    postcssPlugin: 'agistack-scoped-css',
    OnceExit(root) {
      root.walkDecls(decl => {
        parseValue(decl.value).walk(node => {
          if (node.type === 'function' && node.value.toLowerCase() === 'url') return false;
          if ((node.type === 'word' && (/^#[a-f\d]{3,8}$/i.test(node.value) ||
              Object.hasOwn(colors, node.value.toLowerCase()))) ||
              (node.type === 'function' && colorFunctions.test(node.value))) {
            throw decl.error('Hard-coded CSS color. Use a theme variable.');
          }
        });
      });
      const scope = postcss.atRule({
        name: 'scope',
        params: '([data-plugin="' + pluginId + '"]) to ([data-plugin]:not([data-plugin="' + pluginId + '"]))',
      });
      for (const child of [...root.nodes]) {
        if (child.type === 'atrule' && /^(charset|import|namespace)$/i.test(child.name)) {
          if (child.name === 'import') throw child.error('Forbidden external CSS import');
          continue;
        }
        scope.append(child);
      }
      root.append(scope);
    },
  };
}

function purityGuard(root) {
  const physicalRoot = realpathSync(root);
  const check = file => {
    const clean = file.split('?')[0];
    if (!path.isAbsolute(clean)) return;
    const physical = existsSync(clean) ? realpathSync(clean) : clean;
    const normalized = physical.split(path.sep).join('/');
    if (bundledReact.test(normalized)) throw Error('Forbidden bundled React dependency: ' + file);
    if (physical.startsWith(physicalRoot + path.sep)) return;
    if (/\/apps\/web\/|\/plugins\/[^/]+\/(?!contracts\/)/.test(normalized)) {
      throw Error('Forbidden cross-plugin or private host import: ' + file);
    }
  };
  return {
    name: 'agistack-plugin-purity',
    enforce: 'pre',
    resolveId(source, importer) {
      if (sharedModules.includes(source)) return;
      if (/^(?:@\/|@agistack\/web(?:\/|$)|react(?:-dom)?\/)/.test(source)) {
        throw Error('Forbidden host or React import: ' + source);
      }
      if (importer && source.startsWith('.')) check(path.resolve(path.dirname(importer), source));
    },
    load(id) {
      check(id);
    },
    generateBundle(_, bundle) {
      for (const item of Object.values(bundle)) {
        if (item.type === 'chunk') Object.keys(item.modules).forEach(check);
      }
    },
  };
}

/** Produce a browser-native ESM entry. The host owns linked styles for its mounted lifetime. */
export function pluginPreset({
  pluginId, root = process.cwd(), entry = 'src/index.tsx', outDir = 'dist/ui', externalImports = [],
}) {
  if (![pluginId, ...externalImports].every(id =>
    typeof id === 'string' && (sharedModules.includes(id) || validId.test(id)))) {
    throw Error('Invalid plugin ID');
  }
  if (!validId.test(pluginId)) throw Error('Invalid plugin ID');
  const external = new Set([...sharedModules, ...externalImports]);
  return {
    root,
    base: './',
    publicDir: false,
    esbuild: { jsx: 'automatic', jsxDev: false },
    css: { postcss: { plugins: [scopedCss(pluginId)] } },
    plugins: [purityGuard(root), {
      name: 'agistack-plugin-styles',
      enforce: 'post',
      generateBundle(_, bundle) {
        const styles = Object.values(bundle)
          .filter(item => item.type === 'asset' && item.fileName.endsWith('.css'))
          .map(item => 'new URL(' + JSON.stringify('./' + item.fileName) + ',import.meta.url).href');
        if (styles.length) {
          bundle['client.mjs'].code += '\nexport const __agistack_styles = [' + styles.join(',') + '];\n';
        }
      },
    }],
    build: {
      target: 'es2022',
      outDir,
      assetsInlineLimit: 0,
      cssCodeSplit: false,
      modulePreload: false,
      sourcemap: true,
      rollupOptions: {
        external: id => external.has(id),
        input: path.resolve(root, entry),
        preserveEntrySignatures: 'strict',
        output: {
          format: 'es',
          entryFileNames: 'client.mjs',
          chunkFileNames: 'assets/[name].[hash:8].mjs',
          assetFileNames: 'assets/[name].[hash:8][extname]',
        },
      },
    },
  };
}

export { pluginPreset as defineAgiStackPluginBuild };
