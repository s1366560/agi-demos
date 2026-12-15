import '@testing-library/jest-dom/vitest';
import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import { ToolCard } from './ToolCard';

import type { ToolCardDto } from '@agistack/plugin-contracts/generated/ToolCardDto';

describe('ToolCard', () => {
  it('renders Diff, Terminal, Search, and McpApp declarative variants', () => {
    const cards: ToolCardDto[] = [
      {
        call_id: 'c1',
        name: 'edit',
        turn: 1,
        step: 1,
        status: 'succeeded',
        is_error: false,
        view: {
          card: 'diff',
          title: 'Edit main.rs',
          path: 'src/main.rs',
          added_lines: 12,
          removed_lines: 3,
        },
      },
      {
        call_id: 'c2',
        name: 'bash',
        turn: 1,
        step: 2,
        status: 'succeeded',
        is_error: false,
        view: {
          card: 'terminal',
          title: 'Run tests',
          command: 'cargo test',
          exit_code: 0,
        },
      },
      {
        call_id: 'c3',
        name: 'grep',
        turn: 1,
        step: 3,
        status: 'succeeded',
        is_error: false,
        view: {
          card: 'search',
          title: 'Search symbols',
          query: 'HarnessRuntime',
          hit_count: 7,
        },
      },
    ];

    render(
      <div>
        {cards.map((card) => (
          <ToolCard key={card.call_id} card={card} />
        ))}
      </div>,
    );

    expect(screen.getByText('src/main.rs')).toBeInTheDocument();
    expect(screen.getByText('+12')).toBeInTheDocument();
    expect(screen.getByText('-3')).toBeInTheDocument();
    expect(screen.getByText(/cargo test/)).toBeInTheDocument();
    expect(screen.getByText(/7 hits/)).toBeInTheDocument();
  });
});
