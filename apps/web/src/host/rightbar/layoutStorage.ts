import type { RightbarLayoutProps } from '@agistack/plugin-ui-sdk';

type Storage = NonNullable<RightbarLayoutProps['persisted']>;
/** Restrict the browser fallback to the two keys of this layout and session.
 * The isolated document has no access to the host's localStorage. */
export function layoutStorage(port:RightbarLayoutProps): Storage {
  if (port.persisted) return port.persisted;
  const base = 'agistack.rightbar.v2.';
  const layout = base+JSON.stringify([port.storageKey,port.sessionId]);
  const prefs = base+JSON.stringify([port.storageKey]);
  function read(key:string) {
    try { return localStorage.getItem(key); } catch { return null; }
  }
  function legacy() {
    try {
      const prior=JSON.parse(read('agistack.rightbar.v1.'+(port.sessionId ?? 'default')) ?? 'null');
      const width=Number(read('agistack.layout.rightWidth'));
      if (prior || width) return JSON.stringify({right:{open:prior?.expanded===true},width:prior?.width || width || undefined});
    } catch { /* Ignore a damaged legacy geometry record. */ }
    return null;
  }
  return {
    get preferences(){return read(prefs);},
    get layout(){return read(layout) ?? legacy();},
    saveLayout:value=>localStorage.setItem(layout,value),
    savePreferences:value=>localStorage.setItem(prefs,value),
  };
}
