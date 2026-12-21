import '@testing-library/jest-dom/vitest';
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import type { ReactElement } from 'react';
import { UiSurfaceProvider } from '@agistack/plugin-ui-sdk';
import { en } from '../locale';
import {
  SkillContextRow,
  SkillToolRow,
  summarizeSkillProcessGroup,
  UserInvokedSkillChips,
} from './SkillTimelineViews';
import { assembleTimeline } from './timelineAssembler';
import type { TimelineContextItem, TimelineToolItem } from './timelineExtractors';

function renderWithI18n(node: ReactElement) {
  const dict = en as Record<string, string>;
  return render(
    <UiSurfaceProvider
      value={{
        i18n: {
          locale: 'en',
          t: (key, params) => {
            let value = dict[key] ?? key;
            if (params) {
              for (const [k, v] of Object.entries(params)) {
                value = value.replaceAll(`{${k}}`, String(v));
              }
            }
            return value;
          },
          formatDuration: (ms) => `${ms}ms`,
          formatRelativeTime: (ts) => new Date(ts).toLocaleString(),
        },
        Outlet: ({ children, fallback }) => children ?? fallback ?? null,
      }}
    >
      {node}
    </UiSurfaceProvider>,
  );
}

describe('SkillTimelineViews and timelineAssembler skill integration', () => {
  it('renders dedicated SkillToolRow strictly from frozen durable tool output', () => {
    const tool: TimelineToolItem = {
      callId: 'c-skill-1',
      name: 'skill',
      category: 'read',
      turn: 1,
      step: 1,
      status: 'succeeded',
      isError: false,
      rawArguments: JSON.stringify({ name: 'rust-perf' }),
      outputPreview: [
        '<skill_content name="rust-perf">',
        '<skill_resources>',
        'Base directory for this skill: /repo/.agents/skills/rust-perf',
        '</skill_resources>',
        '',
        '<skill_instructions>',
        'Run cargo bench before tuning.',
        '</skill_instructions>',
        '</skill_content>',
      ].join('\n'),
      subCalls: [],
    };
    renderWithI18n(<SkillToolRow tool={tool} />);
    expect(screen.getByText('Loaded skill')).toBeInTheDocument();
    expect(screen.getByText('rust-perf')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Loaded skill rust-perf' }));
    expect(screen.getByText(/Base directory for this skill/)).toBeInTheDocument();
    expect(screen.getByText(/Run cargo bench before tuning/)).toBeInTheDocument();
  });

  it('renders structured skill-catalog disclosure from metadata and attaches /name chips to user turns', () => {
    const events = [
      {
        seq: 1,
        timestamp_ms: 1000,
        event_type: 'turn_start',
        payload: { type: 'turn_start', data: { turn: 1 } },
      },
      {
        seq: 2,
        timestamp_ms: 1001,
        event_type: 'user_message',
        payload: {
          type: 'user_message',
          data: {
            message_id: 'u-1',
            source: { kind: 'user' },
            content: [{ kind: 'text', text: 'Run /deploy-prod now' }],
          },
        },
      },
      {
        seq: 3,
        timestamp_ms: 1002,
        event_type: 'user_message',
        payload: {
          type: 'user_message',
          data: {
            message_id: 'cat-1',
            source: {
              kind: 'injected',
              producer: 'skill-catalog',
              form: 'catalog',
              metadata: {
                digest: 'abc',
                entries: [{ name: 'rust-perf', description: 'Profile Rust' }],
              },
            },
            content: [{ kind: 'text', text: '<system-reminder>catalog</system-reminder>' }],
          },
        },
      },
      {
        seq: 4,
        timestamp_ms: 1003,
        event_type: 'user_message',
        payload: {
          type: 'user_message',
          data: {
            message_id: 'inv-1',
            source: {
              kind: 'injected',
              producer: 'skill-invocation',
              form: 'instructions',
              metadata: { name: 'deploy-prod' },
            },
            content: [
              {
                kind: 'text',
                text: '<skill_content name="deploy-prod"><skill_instructions>Check canary.</skill_instructions></skill_content>',
              },
            ],
          },
        },
      },
    ] as unknown as Parameters<typeof assembleTimeline>[0];

    const turns = assembleTimeline(events);
    expect(turns).toHaveLength(1);
    expect(turns[0].userMessages[0].invokedSkills).toEqual(['deploy-prod']);

    const group = turns[0].items.find((it) => it.kind === 'process_group');
    expect(group?.kind).toBe('process_group');
    const catalogCtx = group && group.kind === 'process_group'
      ? (group.contexts.find((c) => c.producer === 'skill-catalog') as TimelineContextItem)
      : undefined;
    expect(catalogCtx?.metadata).toBeTruthy();

    renderWithI18n(
      <>
        <UserInvokedSkillChips skills={turns[0].userMessages[0].invokedSkills} />
        {catalogCtx && <SkillContextRow item={catalogCtx} />}
      </>,
    );
    expect(screen.getByText('/deploy-prod')).toBeInTheDocument();
    expect(screen.getByText('Available skills (1)')).toBeInTheDocument();
    expect(screen.getByText('rust-perf')).toBeInTheDocument();

    const dict = en as Record<string, string>;
    const t = (key: string, params?: Record<string, string | number>) => {
      let value = dict[key] ?? key;
      if (params) {
        for (const [k, v] of Object.entries(params)) {
          value = value.replaceAll(`{${k}}`, String(v));
        }
      }
      return value;
    };
    const contexts = group && group.kind === 'process_group' ? group.contexts : [];
    expect(summarizeSkillProcessGroup(contexts, t)?.title).toBe('Invoked /deploy-prod');
    expect(
      summarizeSkillProcessGroup(contexts.filter((c) => c.producer === 'skill-catalog'), t)?.title,
    ).toBe('Available skills (1)');
  });
});
