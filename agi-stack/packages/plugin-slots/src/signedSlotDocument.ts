import type { SlotBridgeIdentityV2 } from './portProtocol';
import { parseSlotUi } from './signedSlotUi';

export interface SignedSlotResourceV2 {
  readonly moduleRef: string;
  readonly digest: string;
  readonly source: string;
  readonly target: 'web' | 'desktop-renderer';
  readonly bytes: Uint8Array;
}

const ALLOWED_SOURCE_PREFIXES = ['bundle://', 'marketplace://', 'signed-package://'];

/** Load signed slot bytes into a sandboxed document. A signed: prefix alone is not enough. */
export async function createVerifiedSignedSlotDocumentV2(
  resource: SignedSlotResourceV2,
  mount: SlotBridgeIdentityV2 | string
): Promise<string | null> {
  if (!resource.moduleRef.startsWith('signed:')) return null;
  if (!ALLOWED_SOURCE_PREFIXES.some((prefix) => resource.source.startsWith(prefix))) return null;
  if (resource.target !== 'web' && resource.target !== 'desktop-renderer') return null;
  const nonce = typeof mount === 'string' ? mount : mount.instanceNonce;
  if (!/^[A-Za-z0-9_+/-]+={0,2}$/.test(nonce)) return null;
  const identity = typeof mount === 'string' ? '' : escapeAttribute(JSON.stringify(mount));
  // Hash and parse the same snapshot even if the caller reuses its buffer.
  const bytes = new Uint8Array(resource.bytes);
  const digest = await sha256(bytes);
  if (digest !== resource.digest) return null;
  let parsed: ReturnType<typeof parseSlotUi>;
  try {
    parsed = parseSlotUi(JSON.parse(new TextDecoder().decode(bytes)));
  } catch {
    return null;
  }
  const actions = parsed.actions
    .map(
      (action) => {
        const input = action.input
          ? `<label>${escapeText(action.input.label)}<textarea rows="6" maxlength="32768">${escapeText(JSON.stringify(action.input.initial, null, 2))}</textarea></label>`
          : '';
        return `<section>${input}<button type="button" data-action="${escapeAttribute(action.id)}">${escapeText(action.label)}</button></section>`;
      }
    )
    .join('');
  return `<!doctype html><html data-identity="${identity}"><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'nonce-${nonce}'; style-src 'nonce-${nonce}'; connect-src 'none'; img-src data:; font-src data:; object-src 'none'; base-uri 'none'; form-action 'none'"><style nonce="${nonce}">:root{color-scheme:light dark}:root[data-theme="dark"]{color-scheme:dark}:root[data-theme="light"]{color-scheme:light}body{font:14px system-ui}section{margin-block:1em}textarea{display:block;width:95%;margin:.5em 0;font:13px monospace}button{padding:.4em .7em}</style></head><body><h1>${escapeText(parsed.title)}</h1><nav>${actions}</nav><script nonce="${nonce}">
  const root = document.documentElement;
  const identity = root.dataset.identity ? JSON.parse(root.dataset.identity) : null;
  const source = 'memstack-plugin-slot';
  let port;
  let ready = false;
  const same = m => m && m.source === source && Object.keys(identity).every(k => m[k] === identity[k]);
  if (identity) window.addEventListener('message', event => {
    if (port || event.source !== parent || !same(event.data) || event.data.type !== 'slot:connect' || event.ports.length !== 1) return;
    port = event.ports[0];
    port.onmessage = ({data}) => {
      if (!same(data)) return;
      if (data.type === 'slot:dispose') {
        ready = false;
        port.close();
      } else if (data.type === 'slot:hello' && data.protocol === 2 && data.versions.includes(2)) {
        ready = true;
        port.postMessage({source, ...identity, type: 'slot:ready'});
      } else if (ready && data.type === 'slot:init') {
        root.lang = data.payload.locale;
        root.dataset.theme = data.payload.theme;
      }
    };
    port.start();
  });
  document.querySelectorAll('section').forEach(section=>{
    const field=section.querySelector('textarea');
    const button=section.querySelector('button');
    field?.addEventListener('input',()=>field.setCustomValidity(''));
    button.addEventListener('click',()=>{
      const action={type:'plugin.ui',id:button.dataset.action};
      if(field){try{
        const value=JSON.parse(field.value);
        if(!value || typeof value!=='object' || Array.isArray(value))throw new Error();
        action.payload=value;
      }catch{field.setCustomValidity(field.labels[0].firstChild.textContent);field.reportValidity();return}}
      if (identity) {
        if (ready) port.postMessage({source, ...identity, type:'slot:action', action});
      } else {
        parent.postMessage({source, type:'slot:action', action}, '*');
      }
    })
  })</script></body></html>`;
}

async function sha256(bytes: Uint8Array<ArrayBuffer>): Promise<string> {
  const digest = await crypto.subtle.digest('SHA-256', bytes);
  const hex = [...new Uint8Array(digest)].map((value) => value.toString(16).padStart(2, '0')).join('');
  return `sha256:${hex}`;
}

function escapeText(value: string): string {
  return value.replace(/[&<>]/g, (character) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;' })[character] ?? character);
}

function escapeAttribute(value: string): string {
  return escapeText(value).replace(/"/g, '&quot;');
}
