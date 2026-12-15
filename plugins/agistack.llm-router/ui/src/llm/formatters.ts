export function formatTokens(n: number): string {
  if (!n || n <= 0) return '-';
  if (n >= 1_000_000) {
    const m = n / 1_000_000;
    return Number.isInteger(m) ? `${m}M` : `${m.toFixed(1)}M`;
  }
  if (n >= 1_000) {
    return `${Math.round(n / 1_000)}K`;
  }
  return String(n);
}

export function formatPrice(input: number | null, output: number | null): string | null {
  if (input === null && output === null) return null;
  const fmt = (v: number | null): string => {
    if (v === null) return '-';
    if (v === 0) return '$0';
    return v < 0.1 ? `$${v.toFixed(3)}` : `$${v.toFixed(2)}`;
  };
  return `${fmt(input)} / ${fmt(output)} /1M`;
}
