import React, { useEffect, useState } from 'react';

export interface ProviderLogoProps {
  src?: string | null;
  name: string;
  size?: number;
}

/**
 * Renders a `models.dev` monochrome SVG provider/lab logo (`/logos/{provider}.svg`
 * or `/logos/labs/{lab}.svg`) with automatic dark-theme contrast inversion and a
 * crisp achromatic monogram fallback when offline or unavailable.
 */
export function ProviderLogo({ src, name, size = 18 }: ProviderLogoProps): React.JSX.Element {
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    setFailed(false);
  }, [src]);

  const initials = name
    .trim()
    .split(/[\s\-_/]+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((part) => part[0]?.toUpperCase() ?? '')
    .join('')
    .slice(0, 2);

  if (!src || failed) {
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

  return (
    <span className="llm-logo-wrap" style={{ width: size, height: size }} aria-hidden="true">
      <img
        src={src}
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
