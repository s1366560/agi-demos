import { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { RichPackagePages } from '../../../agi-stack/packages/plugin-marketplace-ui/src/RichPackagePages';
import type { MarketplaceTransport } from '../../../agi-stack/packages/plugin-marketplace-ui/src/client';

const options = new URLSearchParams(location.search);
const target = options.has('desktop') ? 'desktop-renderer' : 'web';
const projectId = options.has('tenant') ? null : 'p';
if (target === 'desktop-renderer') history.replaceState(null, '', '/index.html' + location.search);
const digest = 'sha256:' + 'a'.repeat(64);
const descriptor = { id: 'editor', title: 'Editor', routes: ['/editor'], targets: [target] };
const entry = `
  const draft = document.createElement('input');
  draft.value = localStorage.getItem('draft') || '';
  draft.oninput = () => localStorage.setItem('draft', draft.value);
  const status = document.createElement('output');
  const update = () => status.textContent = window.memstack.handshake.capabilities.join(' ');
  document.body.append(draft, status);
  window.memstack.getContext().then(update);
  window.memstack.onContextChange(update);
  const review = document.createElement('button');
  review.textContent = 'Review';
  review.onclick = () => window.memstack.reviewDevice().catch(() => {});
  document.body.append(review);
  void window.memstack.invoke('listen').catch(() => {});
`;
const hash = Array.from(
  new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(entry))),
  (byte) => byte.toString(16).padStart(2, '0')
).join('');
let response: 'ok' | 'transient' | 'denied' | 'removed' = 'ok';
let principal = 'first';
let approved = false;
const fixture = { aborts: 0, starts: 0, queries: [] as (string | null)[] };
Object.assign(window, { fixture });
const refresh = () => window.dispatchEvent(new Event('focus'));
const transport: MarketplaceTransport = async <T,>(
  path: string,
  options: { signal?: AbortSignal }
) => {
  if (path.includes('/ui?'))
    return {
      ...descriptor,
      schema: 'memstack.rich-page/1',
      target,
      release_digest: digest,
      commands: ['listen'],
      device_tools: ['read'],
      entry: { path: 'page.js', digest: 'sha256:' + hash, bytes_base64: btoa(entry) },
    } as T;
  if (path.endsWith('/commands')) {
    fixture.starts++;
    return new Promise((_resolve, reject) =>
      options.signal!.addEventListener(
        'abort',
        () => {
          fixture.aborts++;
          reject(new DOMException('Aborted', 'AbortError'));
        },
        { once: true }
      )
    );
  }
  const known = new URL(path, location.href).searchParams.get('known_revision');
  fixture.queries.push(known);
  if (response === 'transient' || response === 'denied') {
    const status = response === 'transient' ? 503 : 403;
    throw Object.assign(new Error('HTTP ' + status), { status });
  }
  const revision = (response === 'removed' ? 'b' : principal === 'second' ? 'c' : 'a').repeat(64);
  const head = { revision, principal_id: principal };
  if (known === revision) return { ...head, unchanged: true } as T;
  return {
    ...head,
    items:
      response === 'removed'
        ? []
        : [{ plugin_id: 'editor', actual_digest: digest, status: 'enabled', pages: [descriptor] }],
  } as T;
};
function App() {
  const [revision, setRevision] = useState(0);
  return (
    <>
      {(['ok', 'transient', 'denied', 'removed'] as const).map((choice) => (
        <button
          key={choice}
          onClick={() => {
            response = choice;
            refresh();
          }}
        >
          {choice}
        </button>
      ))}
      <button
        onClick={() => {
          principal = 'second';
          refresh();
        }}
      >
        Switch user
      </button>
      <button onClick={() => setRevision((n) => n + 1)}>Force refresh</button>
      <RichPackagePages
        scope={{ tenantId: 't', projectId }}
        target={target}
        transport={transport}
        revision={revision}
        pathname="/editor"
        navigate={() => {}}
        invokeDevice={async () => ({})}
        readDeviceTools={async () => (approved ? ['read'] : [])}
        reviewDevice={async () => {
          approved = true;
        }}
      />
    </>
  );
}
createRoot(document.getElementById('root')!).render(<App />);
