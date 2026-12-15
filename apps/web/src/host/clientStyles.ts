import { useInsertionEffect } from 'react';

const styles = new Map<string, { link: HTMLLinkElement; users: number }>();

/** The preset exports immutable sibling assets, never arbitrary style URLs. */
export function pluginStyles(moduleUrl: string, exports: object): string[] {
  if (!('__agistack_styles' in exports)) return [];
  const values = exports.__agistack_styles;
  if (!Array.isArray(values)) throw Error('Invalid plugin stylesheet list');
  const prefix = new URL('./assets/', new URL(moduleUrl, location.origin)).href;
  return values.map(value => {
    if (typeof value !== 'string' || !value.startsWith(prefix) ||
        !/^[\w.-]+\.[\w-]{8}\.css$/.test(value.slice(prefix.length))) {
      throw Error('Invalid plugin stylesheet URL');
    }
    return value;
  });
}

/** Several mounted slots may use the same immutable sheet. */
export function usePluginStyles(id: string, urls?: readonly string[]) {
  useInsertionEffect(() => {
    if (!urls?.length) return;
    for (const url of urls) {
      let item = styles.get(url);
      if (!item) {
        const link = document.createElement('link');
        link.rel = 'stylesheet';
        link.dataset.plugin = id;
        link.href = url;
        document.head.append(link);
        item = { link, users: 0 };
        styles.set(url, item);
      }
      item.users++;
    }
    return () => {
      for (const url of urls) {
        const item = styles.get(url);
        if (item && !--item.users) {
          item.link.remove();
          styles.delete(url);
        }
      }
    };
  }, [id, urls]);
}
