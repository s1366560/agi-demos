// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest';
import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, fireEvent, render } from '@testing-library/react';

import { ProviderLogo, isInlineSafeLogoSrc } from './ProviderLogo';
import { resolveProviderIconKey } from './providerIcons';

afterEach(() => {
  cleanup();
});

describe('ProviderLogo (CSP-safe bundled local SVG icons)', () => {
  it('resolves bundled monochrome SVG icons from models.dev URLs and display names without emitting img requests', () => {
    const cases: Array<[string | null, string, string]> = [
      ['https://models.dev/logos/openai.svg', 'OpenAI', 'openai'],
      ['https://models.dev/logos/labs/anthropic.svg', 'Anthropic', 'anthropic'],
      ['https://models.dev/logos/deepseek.svg', 'DeepSeek', 'deepseek'],
      ['https://models.dev/logos/google.svg', 'Google Gemini', 'google'],
      ['https://models.dev/logos/openrouter.svg', 'OpenRouter', 'openrouter'],
      ['https://models.dev/logos/alibaba-cn.svg', 'Alibaba Cloud', 'qwen'],
      ['https://models.dev/logos/moonshotai.svg', 'Moonshot Kimi', 'moonshot'],
      ['https://models.dev/logos/zhipuai.svg', 'Zhipu GLM', 'zhipu'],
      [null, 'Amazon Bedrock', 'bedrock'],
      [null, 'Ollama', 'ollama'],
      [null, 'AutoBroker', 'auto'],
    ];

    for (const [src, name, expectedKey] of cases) {
      expect(resolveProviderIconKey(src, name)).toBe(expectedKey);
      const { container, unmount } = render(<ProviderLogo src={src} name={name} size={20} />);
      expect(container.querySelector('img')).toBeNull();
      const svg = container.querySelector(`svg[data-provider-icon="${expectedKey}"]`);
      expect(svg).not.toBeNull();
      expect(svg).toHaveAttribute('width', '20');
      expect(svg).toHaveAttribute('height', '20');
      unmount();
    }
  });

  it('never issues blocked external https img requests for unmapped providers and falls back to crisp monogram', () => {
    expect(isInlineSafeLogoSrc('https://models.dev/logos/unknown-vendor.svg')).toBe(false);
    expect(isInlineSafeLogoSrc('http://example.invalid/logo.png')).toBe(false);
    expect(isInlineSafeLogoSrc('data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=')).toBe(true);
    expect(isInlineSafeLogoSrc('blob:null/abc-123')).toBe(true);

    const { container } = render(
      <ProviderLogo src="https://models.dev/logos/unknown-vendor.svg" name="Acme Inference" size={20} />,
    );
    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('svg')).toBeNull();
    const fallback = container.querySelector('.llm-logo-fallback');
    expect(fallback).not.toBeNull();
    expect(fallback).toHaveTextContent('AI');
  });

  it('renders inline-safe data URI images and gracefully falls back to monogram on error', () => {
    const dataUri = 'data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=';
    const { container } = render(
      <ProviderLogo src={dataUri} name="Custom Gateway XYZ" size={22} />,
    );
    const img = container.querySelector('img');
    expect(img).not.toBeNull();
    expect(img).toHaveAttribute('src', dataUri);

    fireEvent.error(img!);
    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('.llm-logo-fallback')).toHaveTextContent('CG');
  });
});
