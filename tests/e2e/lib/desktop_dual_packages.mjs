import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync, rmSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { REPO_ROOT } from './env.mjs';
import { release } from './stream_upgrade.mjs';
import { variants as records } from './desktop_dual_records.mjs';
import { variants as panels } from './desktop_dual_panels.mjs';
import { variants as sessions } from './desktop_dual_bot_plan.mjs';

export const variants = { ...sessions, ...records, ...panels };
export const support = ['llm-router', 'agent-runtime', 'tools-workspace', 'ptc-wasm'];

// Vite builds the regular SPA into the disposable profile. The only test
// addition is a sibling of the host canvas, inside the existing SDK context.
// The released shell has no listener or import for this fixture.
export async function buildDesktopWeb(stage) {
  const root = join(REPO_ROOT, 'apps/web');
  const resolve = createRequire(join(root, 'package.json')).resolve;
  const { build } = await import(resolve('vite'));
  const outDir = join(stage, 'web');
  const fixture = join(root, 'src/DesktopSurfaces.jsx');
  const shell = join(root, 'src/host/HostAppShell.tsx');
  let connected = false;
  await build({
    root, logLevel: 'error', build: { outDir, emptyOutDir: false },
    plugins: [{
      name: 'desktop-test-surfaces',
      enforce: 'pre',
      resolveId(id) { if (id === 'test:desktop-surfaces') return fixture; },
      load(id) {
        if (id === fixture) return readFileSync(new URL('./desktop_dual_surface.jsx', import.meta.url), 'utf8');
      },
      transform(source, id) {
        // CDP can discard streamed bodies before response.body() is called.
        // Hash a clone in the test renderer before the loader consumes it.
        // Never issue a second request or derive this from package metadata.
        if (id === join(root,'src/host/frame/resources.ts')) {
          const read = 'const reader = response.body.getReader();';
          assert.ok(source.includes(read));
          return source.replace(read, `
            if (kind === 'module' && url.endsWith('/ui/client.mjs')) {
              const digests = window.__testClientDigests ??= new Map();
              const digest = response.clone().arrayBuffer().then(bytes=>crypto.subtle.digest('SHA-256',bytes))
                .then(result=>Array.from(new Uint8Array(result),b=>b.toString(16).padStart(2,'0')).join(''))
                .catch(()=>null);
              digests.set(new URL(url).pathname,digest);
            }
            ${read}`);
        }
        if (id !== shell) return;
        const anchor = '</SlotSessionProvider></PluginSurface></PackageBindings>';
        assert.ok(source.includes(anchor));
        connected = true;
        return "import {DesktopSurfaces} from 'test:desktop-surfaces';\n" + source.replace(anchor,
          '<DesktopSurfaces host={hostContext} sources={composition.sources} runtimes={runtimes}/>' + anchor);
      },
    }],
  });
  assert.ok(connected);
  return outDir;
}

function describe(kit, id, spec) {
  const unpack = file => execFileSync('tar', ['-xzOf', spec, file], { encoding: 'utf8' });
  const { id: actual, version, runtime } = JSON.parse(unpack('agistack-plugin.json'));
  assert.equal(actual, id);
  assert.ok(runtime.parallel);
  const signature = kit.cli('verify', spec, '--trusted-keys', join(kit.stage, 'trusted.json')).toString();
  const signer = signature.match(/publisher=([0-9a-f]{32})\b/)?.[1];
  assert.ok(signer);
  const sums = unpack('CHECKSUMS.sha256').split('\n');
  function digest(path) {
    const found = sums.filter(line => line.endsWith('  ' + path));
    assert.equal(found.length, 1, id + ' ' + path);
    const hash = found[0].split(' ')[0];
    assert.match(hash, /^[0-9a-f]{64}$/);
    return hash;
  }
  return { id, spec, version, signer, client: digest('ui/client.mjs'), backend: digest('backend/plugin.wasm') };
}

export function distinct(a, b) {
  assert.equal(a.id, b.id);
  assert.equal(a.signer, b.signer);
  assert.notEqual(a.version, b.version, a.id + ' version');
  assert.notEqual(a.client, b.client, a.id + ' identical client');
  assert.notEqual(a.backend, b.backend, a.id + ' identical guest');
}

export function signedPair(kit, name) {
  const variant = variants[name];
  const archives = variant.build ? variant.build(kit) : release(kit, name, variant.edits);
  const [a, b] = archives.map(file => describe(kit, 'agistack.' + name, file));
  distinct(a, b);
  // The pair is now signed. Release this fixture's private Cargo output
  // before compiling the next pair, while keeping both packages for replay.
  if (!variant.build) rmSync(join(kit.stage,'release-'+name,'backend','target'),{recursive:true,force:true});
  return { a, b, variant };
}
