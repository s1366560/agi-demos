import { memo, useLayoutEffect, useRef } from 'react';
import { render } from 'katex';
import 'katex/dist/katex.min.css';

interface Props {
  raw: string;
  tex: string;
  display: boolean;
}

export default memo(function Formula({ raw, tex, display }: Props) {
  const ref = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const element = ref.current;
    if (!element) return;
    try {
      render(tex, element, {
        displayMode: display,
        output: 'htmlAndMathml',
        trust: false,
        throwOnError: true,
        maxExpand: 500,
        maxSize: 10,
      });
    } catch {
      element.textContent = raw;
    }
  }, [raw, tex, display]);
  return <span ref={ref} className={display ? 'md-formula display' : 'md-formula'} />;
});
