import '@testing-library/jest-dom/vitest';
import { describe, expect, it } from 'vitest';

import {
  buildCommandItems,
  detectDraftTrigger,
  filterTriggerItems,
} from './inputTrigger';

describe('Composer unified + / @ inputTrigger engine', () => {
  it('detects leading / slash triggers and trailing @ mention tokens', () => {
    expect(detectDraftTrigger('/pla')).toEqual({
      mode: 'slash',
      query: 'pla',
      startIndex: 0,
    });
    expect(detectDraftTrigger('/plan extra args')).toBeNull();
    expect(detectDraftTrigger('Check @crates/core/src')).toEqual({
      mode: 'at',
      query: 'crates/core/src',
      startIndex: 6,
    });
    expect(detectDraftTrigger('/plan\n')).toBeNull();
    expect(detectDraftTrigger('Read @目录/文档')?.query).toBe('目录/文档');
    expect(detectDraftTrigger('Plain message without triggers')).toBeNull();
  });

  it('builds ADD & COMMANDS sections switching between Plan and Execute modes', () => {
    const execItems = buildCommandItems({ executionMode: 'execute', t: (k) => k });
    expect(execItems.some((i) => i.section === 'add' && i.value === '__attach__')).toBe(true);
    expect(execItems.some((i) => i.section === 'commands' && i.value === '/plan')).toBe(true);
    expect(execItems.some((i) => i.section === 'commands' && i.value === '/fork')).toBe(true);
    expect(execItems.find(i => i.value === '/compact')?.icon).toBe('compact');
    expect(execItems.find(i => i.value === '/clear')?.icon).toBe('clear');

    const planItems = buildCommandItems({ executionMode: 'plan', t: (k) => k });
    expect(planItems.some((i) => i.section === 'commands' && i.value === '/execute')).toBe(true);

    const filtered = filterTriggerItems(execItems, 'fork');
    expect(filtered).toHaveLength(1);
    expect(filtered[0].value).toBe('/fork');
  });

  it('matches skill items strictly by name and ignores User only shortcut badges', () => {
    const skills = [
      {
        id: 'skill:deploy-prod',
        section: 'skills' as const,
        label: '/deploy-prod',
        description: 'Production release',
        shortcut: 'User only',
        icon: 'skill' as const,
        value: '/deploy-prod ',
      },
      {
        id: 'skill:user-audit',
        section: 'skills' as const,
        label: '/user-audit',
        description: 'Audit user accounts',
        icon: 'skill' as const,
        value: '/user-audit ',
      },
    ];
    const matched = filterTriggerItems(skills, 'user');
    expect(matched.map((i) => i.id)).toEqual(['skill:user-audit']);
  });
});
