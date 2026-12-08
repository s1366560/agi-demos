import { useEffect, useState } from 'react';

function resolveVar(property: string, fallback = ''): string {
  if (typeof window === 'undefined') return fallback;
  const value = getComputedStyle(document.documentElement).getPropertyValue(property).trim();
  return value || fallback;
}

function subscribe(listener: () => void): () => void {
  const observer = new MutationObserver(listener);
  observer.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ['class', 'data-theme'],
  });
  return () => observer.disconnect();
}

/** Resolve a CSS custom property. The page document, not the host theme store, owns the value. */
export function useThemeColor(property: string, fallback = ''): string {
  const [resolved, setResolved] = useState(() => resolveVar(property, fallback));
  useEffect(() => {
    const update = () => setResolved(resolveVar(property, fallback));
    update();
    return subscribe(update);
  }, [property, fallback]);
  return resolved;
}

export function useThemeColors<K extends string>(tokenMap: Record<K, string>): Record<K, string> {
  const [resolved, setResolved] = useState(() => {
    const result = {} as Record<K, string>;
    for (const [key, prop] of Object.entries(tokenMap) as Array<[K, string]>) {
      result[key] = resolveVar(prop);
    }
    return result;
  });
  useEffect(() => {
    const update = () => {
      const result = {} as Record<K, string>;
      for (const [key, prop] of Object.entries(tokenMap) as Array<[K, string]>) {
        result[key] = resolveVar(prop);
      }
      setResolved(result);
    };
    update();
    return subscribe(update);
  }, [tokenMap]);
  return resolved;
}
