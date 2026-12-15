import { createRequire } from 'node:module';
import type { Plugin } from 'vite';
import { sharedModules } from '@agistack/plugin-bundler/shared';

const requireModule = createRequire(import.meta.url);
const entries = new Map<string, string>(sharedModules.map(name =>
  [`/__agistack_shared__/${name.replace(/[^a-z0-9-]/g, '_')}.mjs`, name] as const,
));

/** Facades import the host's actual module graph. No second copy of React or the SDK. */
export function sharedModuleMap(): Plugin {
  let building = false;
  return {
    configResolved(config) { building = config.command === 'build'; },
    name: 'agistack-shared-imports',
    resolveId(id) {
      if (entries.has(id)) return id;
    },
    buildStart() {
      if (!building) return;
      for (const id of entries.keys()) {
        this.emitFile({ type: 'chunk', id, preserveSignature: 'strict' });
      }
    },
    load(id) {
      const name = entries.get(id);
      if (!name) return;
      const specifier = JSON.stringify(name);
      if (!name.startsWith('react')) return `export * from ${specifier};`;
      // CommonJS export * cannot reliably synthesize named React hooks in a production bundle.
      const names = Object.keys(requireModule(name)).filter(key =>
        !key.startsWith('__') && key !== 'default' && /^[a-zA-Z_$][\w$]*$/.test(key));
      return `import runtime from ${specifier};
        export default runtime;
        export const { ${names.join(', ')} } = runtime;`;
    },
    transformIndexHtml: {
      order: 'post',
      handler(_html, context) {
        const imports: Record<string, string> = {};
        for (const [id, name] of entries) {
          if (!context.bundle) {
            imports[name] = id;
            continue;
          }
          const chunk = Object.values(context.bundle).find(entry =>
            entry.type === 'chunk' && entry.facadeModuleId === id);
          if (!chunk) throw Error('Missing shared module: ' + name);
          imports[name] = '/' + chunk.fileName;
        }
        return [{
          tag: 'script', attrs: { type: 'importmap', id: 'agistack-shared-modules' },
          children: JSON.stringify({ imports }), injectTo: 'head-prepend',
        }];
      },
    },
  };
}
