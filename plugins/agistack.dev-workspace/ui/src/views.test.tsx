import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { WorkspaceFoldersSettingsCard, WorkspaceSwitcher, WorkspaceStagedFolders, useFolderSelection } from './index';

const primary = { name: 'agi-demos', path: '/repos/agi-demos', is_primary: true };
const extra = { name: 'memory-cloud', path: '/repos/memory-cloud', is_primary: false };
const other = { name: 'other', path: '/repos/other', is_primary: true };
const snapshot = {
  revision: 42, current_root: primary.path, folders: [primary, extra],
  recent_workspaces: [primary.path, other.path],
  workspaces: [
    { primary_root: primary.path, name: primary.name, folders: [primary, extra] },
    { primary_root: other.path, name: other.name, folders: [other] },
  ],
};

function setup() {
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === '/workspace') return snapshot;
    if (path === '/workspace/switch') {
      const { path: current_root } = JSON.parse(String(init?.body));
      return { ...snapshot, current_root, revision: 43, folders: [other] };
    }
    throw new Error('unexpected route ' + path);
  });
  const notify = vi.fn();
  const { sdk } = createTestUiSdk('agistack.dev-workspace', { fetch, ui: { notify } });
  return { fetch, sdk, notify };
}

describe('Workspace selection and settings', () => {
  afterEach(cleanup);

  it('lists mounted folders, switches saved workspaces and protects the last folder', async () => {
    const { sdk, fetch } = setup();
    render(<WorkspaceFoldersSettingsCard sdk={sdk} />);
    expect(screen.getByTestId('workspace-folders-settings')).toBeInTheDocument();
    expect(await screen.findByText(primary.path)).toBeInTheDocument();
    expect(screen.getByText(extra.path)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'other' }));
    expect(await screen.findByText(other.path)).toBeInTheDocument();
    expect(screen.getByLabelText('workspace.removeFolder other')).toBeDisabled();
    expect(fetch).toHaveBeenCalledWith('/workspace/switch', {
      method: 'POST', body: JSON.stringify({ revision: 42, path: other.path }),
    });
  });

  it('supports both inline browser selection and an explicitly supplied native picker', async () => {
    const { sdk, fetch } = setup();
    const onSwitched = vi.fn();
    const onError = vi.fn();
    const props = { sdk, onSwitched, onError };
    const view = render(<WorkspaceSwitcher {...props} />);
    expect(await screen.findByText(primary.name)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /Open/i }));
    fireEvent.click(screen.getByRole('button', { name: other.name }));
    await waitFor(() => expect(onSwitched).toHaveBeenCalledTimes(1));
    const pickWorkspace = vi.fn().mockResolvedValue('/repos/gamma');
    view.rerender(<WorkspaceSwitcher {...props} pickWorkspace={pickWorkspace} />);
    fireEvent.click(screen.getByRole('button', { name: /Open/i }));
    await waitFor(() => expect(onSwitched).toHaveBeenCalledTimes(2));
    expect(pickWorkspace).toHaveBeenCalledTimes(1);
    expect(fetch.mock.calls.filter(([path]) => path === '/workspace/switch')
      .map(([, init]) => JSON.parse(String(init?.body)))).toEqual([
      { path: other.path, revision: 42 }, { path: '/repos/gamma', revision: 43 },
    ]);
    expect(onError).not.toHaveBeenCalled();
  });
});

describe('Multi-folder staging', () => {
  afterEach(cleanup);

  it('uses the first staged entry as primary and ignores mounted folders in add mode', async () => {
    function Picker({ add = false }: { add?: boolean }) {
      const select = useFolderSelection({
        open: true, isAddFolder: add, selectedPath: primary.path, mountedFolders: [primary.path],
        translate: key => key,
      });
      return <>
        <button onClick={() => select.toggleStagePath(primary.path)}>First</button>
        <button onClick={() => select.toggleStagePath(extra.path)}>Extra</button>
        <output>{select.effectiveTargets.join(',')}</output>
        <WorkspaceStagedFolders paths={select.stagedPaths} add={add}
          onRemove={select.toggleStagePath} translate={key => key} />
      </>;
    }
    const picker = render(<Picker />);
    fireEvent.click(screen.getByText('First'));
    fireEvent.click(screen.getByText('Extra'));
    expect(screen.getByRole('status')).toHaveTextContent(primary.path + ',' + extra.path);
    expect(screen.getByText('workspace.primaryBadge')).toBeInTheDocument();
    fireEvent.click(screen.getByLabelText('workspace.remove agi-demos'));
    expect(screen.getByRole('status')).toHaveTextContent(extra.path);
    picker.rerender(<Picker add />);
    fireEvent.click(screen.getByText('First'));
    expect(screen.queryByTestId('miller-staged-folders')).toBeNull();
    fireEvent.click(screen.getByText('Extra'));
    expect(screen.getByRole('status')).toHaveTextContent(extra.path);
    expect(screen.queryByText('workspace.primaryBadge')).toBeNull();
  });
});
