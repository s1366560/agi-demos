import React, { useState } from 'react';
import {
  Activity,
  BookOpen,
  Brain,
  Cpu,
  Layers,
  Plug,
  Puzzle,
  Terminal,
  Users,
  Workflow,
  Wrench,
} from 'lucide-react';

export function isSafeIconUrl(url: string | null | undefined, local: boolean): boolean {
  if (!url) return false;
  return (!local && url.startsWith('https://')) || url.startsWith('data:image/svg+xml;base64,');
}

function fallbackIcon(category?: string, kind?: string) {
  switch (category?.toLowerCase()) {
    case 'models':
      return Cpu;
    case 'runtime':
      return Terminal;
    case 'memory':
    case 'knowledge':
      return Brain;
    case 'automation':
    case 'workflow':
    case 'workflows':
      return Workflow;
    case 'collaboration':
      return Users;
    case 'observability':
      return Activity;
    case 'developer-tools':
      return Wrench;
    case 'integrations':
    case 'extensions':
      return Plug;
    case 'platform':
      return Layers;
    default:
      if (kind === 'mcp') return Plug;
      if (kind === 'declarative') return BookOpen;
      return Puzzle;
  }
}

export interface MarketPluginIconProps {
  iconUrl?: string | null;
  category?: string;
  kind?: string;
  local: boolean;
  size?: number;
}

export function MarketPluginIcon({
  iconUrl,
  category,
  kind,
  local,
  size = 18,
}: MarketPluginIconProps): React.JSX.Element {
  const [failedUrl, setFailedUrl] = useState<string | null>(null);
  const safe = isSafeIconUrl(iconUrl, local) && failedUrl !== iconUrl;

  if (safe && iconUrl) {
    return (
      <img
        src={iconUrl}
        alt=""
        width={size}
        height={size}
        className="market-plugin-icon-img"
        onError={() => setFailedUrl(iconUrl)}
      />
    );
  }

  const FallbackIcon = fallbackIcon(category, kind);
  return (
    <span
      className="market-plugin-icon-fallback"
      aria-hidden="true"
      data-testid="market-plugin-icon-fallback"
    >
      <FallbackIcon size={Math.max(12, size - 4)} />
    </span>
  );
}
