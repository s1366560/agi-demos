import React, { useEffect, useState } from 'react';
import { ProviderGlyph, resolveProviderIconKey } from './providerIcons';

export interface ProviderLogoProps {
  src?: string | null;
  name: string;
  size?: number;
}

/**
 * Only inline data URIs and blob URLs are permitted under the sandboxed
 * plugin-frame CSP (`img-src data: blob:`). Remote HTTPS icon URLs are mapped
 * to bundled local SVG icons or a clean monogram fallback instead.
 */
export function isInlineSafeLogoSrc(src?: string | null): boolean {
  if (!src) return false;
  return src.startsWith('data:image/') || src.startsWith('blob:');
}

/**
 * Renders a bundled monochrome SVG provider/lab icon (adapting to light/dark
 * themes via `currentColor`), falling back to an inline-safe `data:`/`blob:`
 * image or a crisp achromatic monogram without issuing blocked external requests.
 */
export function ProviderLogo({ src, name, size = 18 }: ProviderLogoProps): React.JSX.Element {
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    setFailed(false);
  }, [src]);

  const iconKey = resolveProviderIconKey(src, name);
  if (iconKey) {
    return (
      <span
        className="llm-logo-wrap"
        style={{ width: size, height: size, color: 'var(--text-primary)' }}
        aria-hidden="true"
      >
        <ProviderGlyph iconKey={iconKey} size={size} />
      </span>
    );
  }

  if (isInlineSafeLogoSrc(src) && !failed) {
    return (
      <span className="llm-logo-wrap" style={{ width: size, height: size }} aria-hidden="true">
        <img
          src={src!}
          alt=""
          className="llm-logo-img"
          width={size}
          height={size}
          loading="lazy"
          onError={() => setFailed(true)}
        />
      </span>
    );
  }

  const initials = name
    .trim()
    .split(/[\s\-_/]+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((part) => part[0]?.toUpperCase() ?? '')
    .join('')
    .slice(0, 2);

  return (
    <span
      className="llm-logo-fallback"
      style={{ width: size, height: size, fontSize: Math.max(9, Math.round(size * 0.48)) }}
      aria-hidden="true"
    >
      {initials || '?'}
    </span>
  );
}
