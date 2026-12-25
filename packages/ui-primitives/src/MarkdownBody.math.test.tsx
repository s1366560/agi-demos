import '@testing-library/jest-dom/vitest';
import { render, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import { MarkdownBody } from './MarkdownBody';
import { MathText } from './MarkdownMath';

async function expectMath(container: HTMLElement, count: number) {
  await waitFor(() => expect(container.querySelectorAll('.katex math')).toHaveLength(count));
}

describe('MarkdownBody math', () => {
  it('renders the conversion formulas in a Bot reply alongside bold labels and prose', async () => {
    const text = String.raw`仅用这组虚构数据计算：

- **上周转化率**：\(84 \div 600 \times 100\% = 14.00\%\)
- **本周转化率**：\(128 \div 800 \times 100\% = 16.00\%\)
- **相差**：\(16.00\% - 14.00\% = 2.00\) 个百分点`;
    const { container } = render(<MarkdownBody text={text} allowImages={false} />);
    await expectMath(container, 3);
    expect(container.querySelectorAll('li .katex-html')).toHaveLength(3);
    expect(container.querySelector('strong')).toHaveTextContent('上周转化率');
    expect(container.querySelector('li:last-child')).toHaveTextContent('个百分点');
    expect(container.querySelector('li .katex-html')).toHaveTextContent('14.00%');
    expect(container.querySelector('.katex-display')).toBeNull();
  });

  it('keeps subscripts and operators inside inline equations in paragraphs and tables', async () => {
    const text = String.raw`比较 $x_1 + x_2$ 和 \(a*b*c\)。

| 项目 | 比率 |
| --- | --- |
| 甲 | $\frac{15}{50}$ |`;
    const { container } = render(<MarkdownBody text={text} variant="compact" />);
    await expectMath(container, 3);
    expect(container.querySelectorAll('p math msub')).toHaveLength(2);
    expect(container.querySelector('td math mfrac')).not.toBeNull();
    expect(container.querySelector('em')).toBeNull();
  });

  it('renders bracket and double dollar displays across lines without consuming adjacent text', async () => {
    const text = String.raw`推导如下。

\[
\frac{1}{2} + \frac{1}{2} = 1
\]

$$
\sqrt{9} = 3
$$

结束。`;
    const { container } = render(<MarkdownBody text={text} />);
    await expectMath(container, 2);
    expect(container.querySelectorAll('.katex-display math')).toHaveLength(2);
    expect(container.querySelector('math msqrt')).not.toBeNull();
    expect(container).toHaveTextContent('推导如下。');
    expect(container).toHaveTextContent('结束。');
  });

  it('leaves escaped delimiters, currency and inline or fenced code alone', async () => {
    const text = [
      'Prices are $5 and $10.',
      String.raw`\$literal\$ and \\(example\\)`,
      '`$inline$`',
      '',
      '```tex',
      String.raw`\[x^2\]`,
      '$$y$$',
      '```',
      '',
      'Result: $z^2$',
    ].join('\n');
    const { container } = render(<MarkdownBody text={text} />);
    await expectMath(container, 1);
    expect(container.querySelector('math msup')).not.toBeNull();
    expect(container).toHaveTextContent('Prices are $5 and $10.');
    expect(container).toHaveTextContent(/\$literal\\?\$/);
    expect(container).toHaveTextContent(/\\+\(example\\+\)/);
    expect(container.querySelector('p code')).toHaveTextContent('$inline$');
    expect(container.querySelector('pre code')?.textContent).toBe('\\[x^2\\]\n$$y$$');
  });

  it('shows an unfinished stream verbatim and typesets it once the closing delimiter arrives', async () => {
    const partial = String.raw`求值：\(\frac{2}{3}`;
    const { container, rerender } = render(<MarkdownBody text={partial} />);
    expect(container).toHaveTextContent(partial);
    expect(container.querySelector('math')).toBeNull();
    rerender(<MarkdownBody text={partial + '\\)'} />);
    await expectMath(container, 1);
    expect(container.querySelector('math mfrac')).not.toBeNull();
  });

  it('preserves invalid input as text while rendering a valid neighboring formula', async () => {
    const invalid = String.raw`\(\frac{1}{\)`;
    const { container } = render(<MarkdownBody text={invalid + ' and $a^2$'} />);
    await expectMath(container, 1);
    expect(container).toHaveTextContent(invalid);
    expect(container.querySelector('math msup')).not.toBeNull();
  });

  it('does not activate links or image requests from untrusted TeX', async () => {
    const text = String.raw`\(\href{https://example.test}{link}\)
\(\includegraphics{https://example.test/image.png}\)
\(\sqrt{4}\)`;
    const { container } = render(<MarkdownBody text={text} allowImages={false} />);
    await waitFor(() => expect(container.querySelector('math msqrt')).not.toBeNull());
    expect(container.querySelector('a, img, [href], [src]')).toBeNull();
  });

  it('retains the original checkbox label and table boundaries with math', async () => {
    const { container } = render(<MarkdownBody text={String.raw`- [x] Compare $x_1$ and $x_2$

| input | size |
| --- | --- |
| v | $\left|v\right|$ |`} />);
    await expectMath(container, 3);
    expect(container.querySelector('input')).toHaveAccessibleName('Compare $x_1$ and $x_2$');
    expect(container.querySelectorAll('td')).toHaveLength(2);
    expect(container.querySelector('td:last-child math')).not.toBeNull();
  });

  it('keeps the read-only transcript inert while typesetting formulas', async () => {
    const { container } = render(<MathText text={'[details](https://example.test) $x^2$ `$y$`'} />);
    await expectMath(container, 1);
    expect(container.querySelector('a, img')).toBeNull();
    expect(container).toHaveTextContent('[details](https://example.test)');
    expect(container).toHaveTextContent('$y$');
  });

  it('uses native MathML output in opaque sandbox frames without .katex-html spans', async () => {
    const origOrigin = Object.getOwnPropertyDescriptor(window, 'origin');
    Object.defineProperty(window, 'origin', { value: 'null', configurable: true });
    try {
      const text = String.raw`Inline $\frac{a+b}{c}$ and block:

$$
\sum_{i=1}^{n} x_i^2
$$`;
      const { container } = render(<MarkdownBody text={text} />);
      await expectMath(container, 2);
      expect(container.querySelectorAll('.md-formula.mathml-native')).toHaveLength(2);
      expect(container.querySelector('.md-formula.display.mathml-native')).not.toBeNull();
      expect(container.querySelector('.katex-html')).toBeNull();
      expect(container.querySelector('math mfrac')).not.toBeNull();
      expect(container.querySelector('math munderover')).not.toBeNull();
    } finally {
      if (origOrigin) {
        Object.defineProperty(window, 'origin', origOrigin);
      } else {
        delete (window as unknown as { origin?: unknown }).origin;
      }
    }
  });
});
