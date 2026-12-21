import '@testing-library/jest-dom/vitest';
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import { TeamBoardPanel } from './TeamBoardPanel';

import type { TeamTaskDto } from '@agistack/plugin-contracts/generated/TeamTaskDto';

describe('TeamBoardPanel', () => {
  it('renders 4-column DAG board, summary counts, and filters by blocked/scoped', () => {
    const tasks: TeamTaskDto[] = [
      {
        id: 't-1',
        subject: 'Audit SQLite WAL fork',
        description: 'Verify zero-copy isolation',
        status: 'completed',
        owner_id: 'w-1',
        owner_name: 'rust-1',
        blocked_by: [],
        write_scopes: ['crates/storage-sqlite/**'],
        revision: 3,
      },
      {
        id: 't-2',
        subject: 'Run CI bundle budget gate',
        description: 'Confirm gzipped JS stays below 500 KB',
        status: 'blocked',
        owner_id: null,
        owner_name: null,
        blocked_by: ['t-3'],
        write_scopes: [],
        revision: 1,
      },
      {
        id: 't-3',
        subject: 'Apply Obsidian Precision tokens',
        description: 'Refactor CSS tokens and panels',
        status: 'in_progress',
        owner_id: 'w-2',
        owner_name: 'ui-2',
        blocked_by: [],
        write_scopes: ['apps/web/src/styles/**'],
        revision: 2,
      },
    ];

    render(<TeamBoardPanel tasks={tasks} />);

    expect(screen.getByText('3 tasks')).toBeInTheDocument();
    expect(screen.getByText('1 active')).toBeInTheDocument();
    expect(screen.getByText('1 blocked')).toBeInTheDocument();
    expect(screen.getByText('1 completed')).toBeInTheDocument();
    expect(screen.getByText('0 ready')).toBeInTheDocument();
    expect(screen.getByText('blocked by: t-3')).toBeInTheDocument();
    expect(screen.getByText('scopes: apps/web/src/styles/**')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Blocked' }));
    expect(screen.getByText('Run CI bundle budget gate')).toBeInTheDocument();
    expect(screen.queryByText('Apply Obsidian Precision tokens')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Write Scopes' }));
    expect(screen.getByText('Apply Obsidian Precision tokens')).toBeInTheDocument();
    expect(screen.queryByText('Run CI bundle budget gate')).not.toBeInTheDocument();

    const inspectButtons = screen.getAllByRole('button', { name: 'Inspect details' });
    fireEvent.click(inspectButtons[0]);
    expect(screen.getByTestId('team-task-detail-t-3')).toBeInTheDocument();
    expect(screen.getByText(/#t-2 Run CI bundle budget gate/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Cancel subagent' })).toBeInTheDocument();
  });
});
