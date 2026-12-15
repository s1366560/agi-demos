import { lazy, memo, Suspense, useMemo, type ReactNode } from 'react';

const Formula = lazy(() => import('./Formula').catch(() => ({
  default: memo(({ raw }: { raw: string }) => <>{raw}</>),
})));

const closers: Record<string, string> = { '\\(': '\\)', '\\[': '\\]', '$': '$', '$$': '$$' };

function closingIndex(source: string, start: number, opener: string, display: boolean) {
  // Bound lookahead on unfinished streams. A single dollar may not span lines,
  // eat the start of a display, or close immediately before another price.
  if (opener === '$' && /\s/.test(source[start])) return -1;
  const end = Math.min(start + 4096, source.length);
  for (let i = start; i < end; i++) {
    if (source[i] === '\n' && (!display || source.startsWith('```', i + 1))) break;
    if (source.startsWith(closers[opener], i)) {
      if (opener === '$' && (/\s/.test(source[i - 1]) || /[\d$]/.test(source[i + 1]))) return -1;
      return i;
    }
    if (source[i] === '\\') i++;
  }
  return -1;
}

// Protect math before block and inline parsing. In particular, pipes, stars
// and underscores in TeX must not turn into table cells or emphasis.
export function extractMath(source: string) {
  const formulas: { raw: string; tex: string; display: boolean }[] = [];
  if (!/[$\\]/.test(source) || source.includes('\0')) {
    const unchanged = (s: string) => s;
    return { markdown: source, render: unchanged, original: unchanged };
  }
  const token = /^```[\w.+-]*[ \t]*$|`[^`\n]+`|!?\[[^\]\n]*\]\([^)]+\)|\\[\\$]|\\(?:\(|\[)|\${1,2}/gm;
  const fenceEnd = /^```[ \t]*$/gm;
  let markdown = '';
  let last = 0;
  let match;
  while ((match = token.exec(source))) {
    const opener = match[0];
    if (opener.startsWith('```')) {
      fenceEnd.lastIndex = token.lastIndex;
      if (!fenceEnd.exec(source)) break;
      token.lastIndex = fenceEnd.lastIndex;
      continue;
    }
    if (!Object.hasOwn(closers, opener)) continue;
    const display = opener === '$$' || opener === '\\[';
    const end = closingIndex(source, token.lastIndex, opener, display);
    if (end < 0) continue;
    const tex = source.slice(token.lastIndex, end);
    token.lastIndex = end + opener.length;
    if (!tex.trim()) continue;
    markdown += source.slice(last, match.index) + '\0' + formulas.length + '\0';
    last = token.lastIndex;
    formulas.push({ raw: source.slice(match.index, last), tex, display });
  }
  const slot = /\0(\d+)\0/g;
  function original(text: string) {
    return text.replace(slot, (_, index) => formulas[Number(index)].raw);
  }
  function render(text: string): ReactNode {
    if (!text.includes('\0')) return text;
    return text.split(slot).map((part, index) => {
      if (index % 2 === 0) return part;
      const formula = formulas[Number(part)];
      return <Suspense key={part} fallback={formula.raw}><Formula {...formula} /></Suspense>;
    });
  }
  return { markdown: markdown + source.slice(last), render, original };
}

// Read-only Bot transcripts stay plain text outside formulas, including links.
export function MathText({ text }: { text: string }) {
  const { markdown, render } = useMemo(() => extractMath(text), [text]);
  return render(markdown);
}
