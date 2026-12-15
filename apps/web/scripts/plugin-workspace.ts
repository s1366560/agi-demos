import { readFileSync, realpathSync } from 'node:fs';
import { isBuiltin } from 'node:module';
import path from 'node:path';
import ts from 'typescript';
import type { Plugin, ResolvedConfig } from 'vite';
import { defaultExclude, defaultInclude } from 'vitest/config';

// Start globbing at the workspace root so Vitest excludes still match external packages.
export function workspaceTestFiles(repo: string) {
  return {
    dir: repo,
    include: defaultInclude.flatMap((glob) => [
      `apps/web/${glob}`,
      `packages/*/${glob}`,
      `plugins/*/{backend,contracts,ui,tests}/${glob}`,
    ]),
    exclude: [...defaultExclude, '**/target/**'],
  };
}

const sourceExtensions = ['.ts', '.tsx', '.mts', '.cts', '.js', '.jsx', '.mjs', '.cjs'];
const ignored = ['**/node_modules/**', '**/dist/**', '**/target/**', '**/coverage/**'];

function pluginId(root: string, filename: string) {
  const [owner, ...parts] = path.relative(root, filename).split(path.sep);
  if (!parts.length || owner === '..' || parts.includes('node_modules')) return undefined;
  return owner;
}

// An unlinked or not-yet-built workspace package won't necessarily resolve in Vite.
function privatePackages(repo: string): Map<string, string> {
  const owners = new Map<string, string>();
  for (const filename of ts.sys.readDirectory(repo, ['.json'], ignored, [
    'apps/*/package.json', 'plugins/*/backend/package.json', 'plugins/*/ui/package.json',
  ])) {
    const { name } = JSON.parse(readFileSync(filename, 'utf8'));
    if (name) owners.set(name, pluginId(path.join(repo, 'plugins'), filename) ?? '');
  }
  return owners;
}

function imports(filename: string, source: string) {
  const file = ts.createSourceFile(filename, source, ts.ScriptTarget.Latest);
  const references: { line: number; specifier: string; typeOnly: boolean }[] = [];
  function add(value: ts.Node, typeOnly = false) {
    const line = file.getLineAndCharacterOfPosition(value.getStart(file)).line + 1;
    if (!ts.isStringLiteralLike(value)) {
      throw new Error(`${filename}:${line}: plugin imports require literal specifiers`);
    }
    references.push({ line, specifier: value.text, typeOnly });
  }
  function visit(node: ts.Node) {
    if (ts.isImportDeclaration(node)) {
      add(node.moduleSpecifier, node.importClause?.isTypeOnly);
    } else if (ts.isExportDeclaration(node)) {
      if (node.moduleSpecifier) add(node.moduleSpecifier, node.isTypeOnly);
    } else if (ts.isExternalModuleReference(node)) {
      add(node.expression);
    } else if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument)) {
      add(node.argument.literal, true);
    } else if (ts.isCallExpression(node) && node.arguments.length) {
      const expr = node.expression;
      if (expr.kind === ts.SyntaxKind.ImportKeyword || (ts.isIdentifier(expr) && expr.text === 'require')) {
        add(node.arguments[0]);
      } else if (ts.isPropertyAccessExpression(expr) && expr.name.text === 'glob'
        && ts.isMetaProperty(expr.expression)) {
        const arg = node.arguments[0];
        if (ts.isArrayLiteralExpression(arg)) arg.elements.forEach((element) => add(element));
        else add(arg);
      }
    }
    ts.forEachChild(node, visit);
  }
  visit(file);
  return references;
}

export function pluginBoundaries(repo: string): Plugin {
  const root = path.join(repo, 'plugins');
  const owners = privatePackages(repo);
  // Resolve original files in dev. Normal browser resolution would prebundle
  // test/config imports into apps/web/node_modules/.vite before the boundary check.
  let scan: ReturnType<ResolvedConfig['createResolver']> | undefined;
  const configs = new Map<string, ts.CompilerOptions>();
  function options(filename: string) {
    const config = ts.findConfigFile(path.dirname(filename), ts.sys.fileExists);
    if (!config) return { moduleResolution: ts.ModuleResolutionKind.Bundler };
    if (!configs.has(config)) {
      const parsed = ts.getParsedCommandLineOfConfigFile(config, {}, {
        ...ts.sys,
        onUnRecoverableConfigFileDiagnostic(diagnostic) {
          throw new Error(ts.flattenDiagnosticMessageText(diagnostic.messageText, '\n'));
        },
      });
      configs.set(config, parsed?.options ?? {});
    }
    return configs.get(config)!;
  }

  async function check(filename: string, source: string, resolve: (id: string) => Promise<string | undefined>) {
    const owner = pluginId(root, filename);
    if (!owner) return;
    const compilerOptions = options(filename);
    for (const { line, specifier, typeOnly } of imports(filename, source)) {
      const fail = () => {
        throw new Error(`${path.relative(repo, filename)}:${line}: forbidden plugin import "${specifier}"`);
      };
      const id = specifier.replace(/[?].*$/, '').replaceAll('\\', '/');
      const bare = id.startsWith('@') ? id.split('/').slice(0, 2).join('/') : id.split('/')[0];
      if (id.startsWith('@/') || /^file:/i.test(id) || (owners.has(bare) && owners.get(bare) !== owner)) fail();
      if (id.startsWith('.') || path.isAbsolute(id)) {
        if (pluginId(root, path.resolve(path.dirname(filename), id)) !== owner) fail();
      }
      // Validate resolved paths too. TypeScript aliases, Vite aliases and symlinks
      // can point at a private file without naming the target package directly.
      const typed = ts.resolveModuleName(id, filename, compilerOptions, ts.sys).resolvedModule;
      // A declaration-only contract package has no JS entry for Vite to resolve.
      const runtime = typeOnly && typed ? undefined : await resolve(specifier);
      for (const resolved of [typed?.resolvedFileName, runtime]) {
        if (!resolved || !path.isAbsolute(resolved)) continue;
        const target = resolved.split('?')[0];
        const physical = ts.sys.fileExists(target) ? realpathSync(target) : target;
        const [area, other, kind] = path.relative(repo, physical).split(path.sep);
        if (area === 'apps' || (area === 'plugins' && other !== owner && kind !== 'contracts')) fail();
      }
    }
  }

  return {
    name: 'agistack-plugin-boundaries',
    enforce: 'pre',
    configResolved(config) {
      if (config.command === 'serve') scan = config.createResolver({ scan: true });
    },
    async buildStart() {
      for (const filename of ts.sys.readDirectory(root, ['.json'], ignored, [
        '*/ui/package.json', '*/contracts/package.json', '*/backend/package.json',
      ])) {
        const source = JSON.parse(readFileSync(filename, 'utf8'));
        for (const field of ['dependencies', 'devDependencies', 'peerDependencies', 'optionalDependencies']) {
          for (const dependency of Object.keys(source[field] ?? {})) {
            if (owners.has(dependency) && owners.get(dependency) !== pluginId(root, filename)) {
              throw new Error(`${path.relative(repo, filename)}: forbidden plugin dependency "${dependency}"`);
            }
          }
        }
      }
      // Check even disabled plugins and type-only imports that tree shaking would drop.
      for (const filename of ts.sys.readDirectory(root, sourceExtensions, ignored, ['*/**/*'])) {
        await check(filename, readFileSync(filename, 'utf8'), async (id) => {
          // The workspace scan includes Node-only guest tests. Leave browser
          // resolution of their builtins to transform if actually imported.
          if (id.startsWith('node:') && isBuiltin(id)) return undefined;
          if (scan) return scan(id, filename);
          return (await this.resolve(id, filename, { skipSelf: true }))?.id;
        });
      }
    },
    async transform(code, id) {
      const filename = id.split('?')[0];
      if (!filename.startsWith(root + path.sep) || !sourceExtensions.includes(path.extname(filename))) return;
      await check(filename, code, async (ref) =>
        scan ? scan(ref, filename) : (await this.resolve(ref, filename, { skipSelf: true }))?.id,
      );
    },
  };
}
