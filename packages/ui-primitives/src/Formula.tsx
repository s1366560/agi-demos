import { memo, useLayoutEffect, useRef } from 'react';
import { render } from 'katex';

interface Props {
  raw: string;
  tex: string;
  display: boolean;
}

function useNativeMathMl(): boolean {
  return typeof window !== 'undefined' && window.origin === 'null';
}

let katexStylesPromise: Promise<unknown> | null = null;
function ensureKatexStyles(): void {
  if (!katexStylesPromise) {
    katexStylesPromise = import('katex/dist/katex.min.css').catch(() => {
      katexStylesPromise = null;
    });
  }
}

export default memo(function Formula({ raw, tex, display }: Props) {
  const ref = useRef<HTMLSpanElement>(null);
  const nativeMathMl = useNativeMathMl();
  useLayoutEffect(() => {
    if (!nativeMathMl) {
      ensureKatexStyles();
    }
    const element = ref.current;
    if (!element) return;
    try {
      render(tex, element, {
        displayMode: display,
        output: nativeMathMl ? 'mathml' : 'htmlAndMathml',
        trust: false,
        throwOnError: true,
        maxExpand: 500,
        maxSize: 10,
      });
    } catch {
      element.textContent = raw;
    }
  }, [raw, tex, display, nativeMathMl]);
  const className = [
    'md-formula',
    display ? 'display' : '',
    nativeMathMl ? 'mathml-native' : '',
  ]
    .filter(Boolean)
    .join(' ');
  return <span ref={ref} className={className} />;
});
