import fs from 'node:fs';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';

import { themeRuntime } from '@/theme/themeRuntime';

describe('ThemeRuntime & Dual-Theme CSS Token Hygiene', () => {
  afterEach(() => {
    themeRuntime.resetDefaults();
    localStorage.clear();
  });

  it('switches Light / Dark / System modes and syncs document attributes & typography tokens', () => {
    themeRuntime.setPreference('light');
    expect(themeRuntime.getSnapshot().preference).toBe('light');
    expect(themeRuntime.getSnapshot().resolved).toBe('light');
    expect(document.documentElement.getAttribute('data-theme')).toBe('light');
    expect(document.documentElement.getAttribute('data-theme-source')).toBe('light');

    themeRuntime.setPreference('dark');
    expect(themeRuntime.getSnapshot().resolved).toBe('dark');
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark');

    themeRuntime.setFontSize('text', 16);
    themeRuntime.setFontSize('code', 14);
    themeRuntime.setFontSize('terminal', 15);
    expect(document.documentElement.style.getPropertyValue('--font-size-text')).toBe('16px');
    expect(document.documentElement.style.getPropertyValue('--font-size-code')).toBe('14px');
    expect(document.documentElement.style.getPropertyValue('--font-size-terminal')).toBe('15px');

    // Bounds clamping
    themeRuntime.setFontSize('text', 99);
    expect(themeRuntime.getSnapshot().fontSizes.text).toBe(18);
    themeRuntime.setFontSize('code', 4);
    expect(themeRuntime.getSnapshot().fontSizes.code).toBe(11);
  });

  it('enforces zero hardcoded hex/rgba color literals in feature CSS outside tokens.css', () => {
    const stylesDir = path.resolve(process.cwd(), 'src/styles');
    const packageStyles = ['../../plugins', '../../packages/ui-primitives'].flatMap(root => {
      const folder = path.resolve(process.cwd(), root);
      return fs.readdirSync(folder).flatMap(child => {
        const src = child === 'src' ? path.join(folder, child) : path.join(folder, child, 'ui/src');
        if (!fs.existsSync(src)) return [];
        return fs.readdirSync(src, { recursive: true, encoding: 'utf8' })
          .filter(name => name.endsWith('.css')).map(name => path.join(src, name));
      });
    });
    const files = [...fs.readdirSync(stylesDir)
      .filter(name => name.endsWith('.css') && name !== 'tokens.css')
      .map(name => path.join(stylesDir, name)), ...packageStyles];

    expect(files.length).toBeGreaterThan(0);

    const violations: string[] = [];
    const colorPattern = /#[0-9a-fA-F]{3,8}\b|rgba?\s*\(/g;

    for (const file of files) {
      const content = fs.readFileSync(file, 'utf8');
      const lines = content.split('\n');
      lines.forEach((line, idx) => {
        const trimmed = line.trim();
        if (trimmed.startsWith('/*') || trimmed.startsWith('*')) return;
        const matches = line.match(colorPattern);
        if (matches) {
          violations.push(`${file}:${idx + 1}: ${matches.join(', ')}`);
        }
      });
    }

    expect(violations).toEqual([]);
  });
});
