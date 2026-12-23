import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { build } from 'esbuild';
import { parse } from 'smol-toml';
import ts from 'typescript';

// Inspect source without evaluating plugin code in the Node build process.
function literalMap(node, label, allowed) {
  const entries = new Map();
  if (!node) return entries;
  if (!ts.isObjectLiteralExpression(node)) throw new Error(`Expected a literal ${label} object`);
  for (const member of node.properties) {
    if (!member.name || !(ts.isIdentifier(member.name) || ts.isStringLiteral(member.name))) {
      throw new Error(`Dynamic key or spread in ${label}`);
    }
    const key = member.name.text;
    if (!key.trim() || key === '__proto__' || entries.has(key)) {
      throw new Error(`Invalid or duplicate ${label} key: ${key}`);
    }
    const hook = label === 'plugin' && ['activate', 'onConfigChange', 'dispose'].includes(key);
    if (allowed && !hook) {
      if (!allowed.includes(key) || !ts.isPropertyAssignment(member)) {
        throw new Error(`Unknown or non-literal ${label} property: ${key}`);
      }
    } else if (!ts.isMethodDeclaration(member) && !(ts.isPropertyAssignment(member) &&
        (ts.isFunctionExpression(member.initializer) || ts.isArrowFunction(member.initializer)))) {
      throw new Error(`Expected an inline handler for ${label} ${key}`);
    }
    entries.set(key, member.initializer);
  }
  return entries;
}

function implementation(source) {
  const file = ts.createSourceFile('index.ts', source, ts.ScriptTarget.ES2022);
  const imported = file.statements.some((statement) => {
    if (!ts.isImportDeclaration(statement) || statement.moduleSpecifier.text !== '@agistack/plugin-sdk') {
      return false;
    }
    const bindings = statement.importClause?.namedBindings;
    return bindings && ts.isNamedImports(bindings) && bindings.elements.some((item) =>
      !item.propertyName && item.name.text === 'definePlugin');
  });
  const call = file.statements.find((statement) =>
    ts.isExportAssignment(statement) && !statement.isExportEquals)?.expression;
  if (!imported || !call || !ts.isCallExpression(call) || !ts.isIdentifier(call.expression)
    || call.expression.text !== 'definePlugin' || call.arguments.length !== 1) {
    throw new Error('Expected export default definePlugin({...}) from @agistack/plugin-sdk');
  }
  return literalMap(call.arguments[0], 'plugin', ['tools', 'routes', 'events']);
}

function compare(group, declared, callbacks) {
  const keys = new Set();
  for (const key of declared) {
    if (typeof key !== 'string' || !key.trim() || keys.has(key)) {
      throw new Error(`Invalid or duplicate ${group}: ${key}`);
    }
    keys.add(key);
    if (!callbacks.has(key)) throw new Error(`Missing ${group} implementation: ${key}`);
  }
  for (const key of callbacks.keys()) {
    if (!keys.has(key)) throw new Error(`Undeclared ${group}: ${key}`);
  }
}

export function checkSignatures(source, manifest) {
  const { runtime, permissions, routes = [], events = {} } = manifest;
  if (!['2.0', '2.1', '2.2'].includes(manifest.schema_version) || runtime?.kind !== 'wasm_js'
    || ![manifest.id, manifest.name, manifest.version].every((v) => typeof v === 'string' && v.trim())) {
    throw new Error('Expected a Schema v2 wasm_js manifest with id, name and version');
  }
  if ('execution' in runtime || 'activation' in runtime) {
    throw new Error('Process activation requires a wasm_module backend');
  }
  if (typeof runtime.entry !== 'string'
    || !/^(?:[\w-]+\/)*[\w.-]+\.m?js$/.test(runtime.entry) || runtime.entry.includes('..')) {
    throw new Error('Expected a safe relative .js or .mjs runtime.entry');
  }

  const permissionsList = [...(permissions?.required ?? []), ...(permissions?.optional ?? [])];
  function requireDeclaration(capability) {
    if (!permissionsList.some((p) => p === capability ||
      (p.endsWith('*') && capability.startsWith(p.slice(0, -1))))) {
      throw new Error(`Missing permission declaration: ${capability}`);
    }
  }

  const plugin = implementation(source);
  const toolNames = (runtime.tools ?? []).map((tool) => tool.name);
  compare('tools', toolNames, literalMap(plugin.get('tools'), 'tools'));
  const toolTopics = new Set(toolNames.map((tool) => `tools.invoke.${tool}`));
  if (toolTopics.size) requireDeclaration('event:intercept:tools.catalog');
  for (const topic of toolTopics) requireDeclaration(`event:handle:${topic}`);

  const routeKeys = routes.map(({ method, path }) => {
    if (!['GET', 'POST', 'PUT', 'PATCH', 'DELETE'].includes(method)
      || !path.startsWith('/') || path.includes('..')) throw new Error(`Invalid route: ${method} ${path}`);
    requireDeclaration(`route:register:${path}`);
    return `${method} ${path}`;
  });
  compare('routes', routeKeys, literalMap(plugin.get('routes'), 'routes'));

  const groups = ['subscribes', 'handles', 'intercepts'];
  const handlers = literalMap(plugin.get('events'), 'events', groups);
  for (const group of groups) {
    const topics = (events[group] ?? []).map((spec) => spec.topic);
    if (new Set(topics).size !== topics.length) throw new Error(`duplicate ${group} topic`);
    // PackageZeroPrivilegePlugin installs these two callbacks on behalf of tools.
    const custom = topics.filter((topic) =>
      !(group === 'handles' && toolTopics.has(topic)) &&
      !(group === 'intercepts' && toolTopics.size && topic === 'tools.catalog'));
    compare(group, custom, literalMap(handlers.get(group), group));
    for (const topic of custom) requireDeclaration(`event:${group.slice(0, -1)}:${topic}`);
  }
}

function typecheck(entry, sdkEntry) {
  const program = ts.createProgram([entry], {
    module: ts.ModuleKind.ESNext, moduleResolution: ts.ModuleResolutionKind.Bundler,
    target: ts.ScriptTarget.ES2022, lib: ['lib.es2022.d.ts'], types: [],
    strict: true, noEmit: true, skipLibCheck: true,
    paths: sdkEntry ? { '@agistack/plugin-sdk': [sdkEntry] } : undefined,
  });
  const diagnostics = ts.getPreEmitDiagnostics(program);
  if (diagnostics.length) {
    throw new Error(ts.formatDiagnostics(diagnostics, {
      getCanonicalFileName: (name) => name, getCurrentDirectory: process.cwd, getNewLine: () => '\n',
    }));
  }
}

/** Compile one source plugin. The host appends its invocation footer to the
 * emitted function body, so handler and hook names must remain in the outer scope.
 * @param {string} root
 * @param {string} output
 * @param {{ sdkEntry?: string }} [options] Explicit SDK path for local CLI builds.
 */
export async function buildPlugin(root, output, { sdkEntry = undefined } = {}) {
  const entry = resolve(root, 'backend/src/index.ts');
  const manifest = parse(await readFile(join(root, 'agistack-plugin.toml'), 'utf8'));
  const source = await readFile(entry, 'utf8');
  checkSignatures(source, manifest);
  typecheck(entry, sdkEntry);
  const result = await build({
    stdin: { contents: source, loader: 'ts', resolveDir: dirname(entry), sourcefile: 'index.ts' },
    alias: sdkEntry ? { '@agistack/plugin-sdk': sdkEntry } : undefined,
    platform: 'neutral', bundle: true, format: 'iife', globalName: '__pluginEntry',
    target: 'es2022', minify: true, write: false,
    logOverride: { 'unsupported-dynamic-import': 'error', 'unsupported-require-call': 'error' },
    footer: {
      js: 'const {activate,onConfigChange,dispose,handleTool,handleRoute,handleEvent,handleEventRequest,interceptEvent}=__pluginEntry.default(host);',
    },
  });
  const bundle = join(output, manifest.runtime.entry);
  await mkdir(dirname(bundle), { recursive: true });
  await writeFile(bundle, result.outputFiles[0].contents);
  await writeFile(join(output, 'agistack-plugin.json'), JSON.stringify(manifest, null, 2) + '\n');
}
