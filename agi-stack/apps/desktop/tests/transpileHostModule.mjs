import { existsSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const require = createRequire(import.meta.url);
const ts = require('typescript');
const cache = new Map();
const srcRoot = fileURLToPath(new URL('../src/', import.meta.url));
const distRoot = '/tmp/agistack-desktop-test-dist/src/';

export function loadHostModule(relativePath) {
  return loadUrl(pathToFileURL(join(srcRoot, relativePath)));
}

function loadUrl(url) {
  const key = url.href;
  if (cache.has(key)) return cache.get(key);
  const module = { exports: {} };
  cache.set(key, module.exports);
  const filename = fileURLToPath(url);
  const code = ts.transpileModule(readFileSync(filename, 'utf8'), {
    fileName: filename,
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2022,
      jsx: ts.JsxEmit.ReactJSX,
    },
  }).outputText;
  const localRequire = (name) => {
    if (!name.startsWith('.')) return require(name);
    const base = fileURLToPath(new URL(name, url));
    const stem = base.replace(/\.(tsx|ts|js)$/u, '');
    const relative = stem.startsWith(srcRoot) ? stem.slice(srcRoot.length) : null;
    if (relative) {
      const compiled = join(distRoot, `${relative}.js`);
      if (existsSync(compiled)) return require(compiled);
    }
    for (const suffix of ['.ts', '.tsx']) {
      if (existsSync(stem + suffix)) return loadUrl(pathToFileURL(stem + suffix));
    }
    return require(base);
  };
  new Function('require', 'module', 'exports', code)(localRequire, module, module.exports);
  return module.exports;
}
