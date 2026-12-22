// Rebuild the same project in place. signedPackages().pack caches by source path.
import { appendFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { signedPackages } from './signed_packages.mjs';
import { REPO_ROOT } from './env.mjs';

export const localId = 'demo.local-market';
export const indexId = 'agistack-local';
export const api = '/api/v1/plugins';

export function localProject(t, { notifications = false } = {}) {
  const kit = signedPackages();
  t.after(kit.cleanup);
  const archives = join(kit.stage, 'local packages');
  const src = join(kit.stage, localId);
  mkdirSync(archives);
  kit.cli('init', src, '--template', 'ts-fullstack');
  const manifest = join(src, 'agistack-plugin.toml');
  appendFileSync(manifest, `
[settings.defaults]
label = "default"
[settings.schema]
type = "object"
[settings.schema.properties.label]
type = "string"
`);
  const initial = readFileSync(manifest, 'utf8');
  const source = notifications ? initial.replace('[permissions]', '[permissions]\noptional = ["ui:notify"]') +
    '\n[ui.notifications]\ntypes = ["notice"]\n' : initial;
  const publish = (revision, { version = '0.1.0', fail = false } = {}) => {
    writeFileSync(manifest, source.replace('version = "0.1.0"', 'version = "' + version + '"'));
    writeFileSync(join(src, 'backend/src/index.ts'), `
      import { definePlugin } from '@agistack/plugin-sdk';
      export default definePlugin({
        ${fail ? 'activate() { throw new Error("activation rejected"); },' : ''}
        routes: { 'GET /hello'() { return {status: 200, body: {revision: ${revision}}}; } },
      });
    `);
    writeFileSync(join(src, 'ui/src/index.tsx'), notifications ? `
      import { usePluginSdk } from '@agistack/plugin-ui-sdk';
      export default function View() {
        const sdk = usePluginSdk();
        return <button data-testid="local-market-active"
          onClick={() => sdk.ui.publishNotice?.({ id: 'demo', title: 'Signed plugin reminder' })}>
          Revision ${revision}
        </button>;
      }
    ` : `
      export default function View() {
        return <div data-testid="local-market-active">Revision ${revision}</div>;
      }
    `);
    kit.cli('publish', src, '--key', join(kit.stage, 'publisher.key'), '--target', 'dir://' + archives);
  };
  return { kit, archives, publish, webDist: process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT, 'apps/web/dist') };
}
