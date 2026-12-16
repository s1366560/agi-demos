import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { AgentSettings } from '@agistack/agent-runtime-ui/preferences';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';
import { render, testSdk } from '../render';

afterEach(() => {
  act(() => useSessionStore.getState().reset());
});

function settings(canChange: boolean, canManageConfig = true) {
  const sdk = testSdk('agent-runtime');
  let preset = 'read_only';
  const requests: string[] = [];
  const routes = {
    ...sdk.routes,
    fetch: async <T,>(path: string, init?: RequestInit) => {
      requests.push((init?.method ?? 'GET') + ' ' + path);
      if (init?.method === 'PUT') preset = JSON.parse(String(init.body)).preset;
      return { preset, can_change: canChange } as T;
    },
  };
  const onSave = vi.fn(async (_id: string, next: Record<string, unknown>) => { preset = String(next.preset); });
  const onReloadConfig = vi.fn(async () => ({ preset: 'workspace_write' }));
  render(<AgentSettings sdk={{...sdk, routes}} section={{
    plugin_id: 'agistack.agent-runtime', plugin_name: 'Agent runtime', description: '',
    scope: 'tenant', category: 'agent-loop', schema: null, ui_schema: {}, secret_fields: [],
    value: { preset: 'workspace_write' }, settings_view: null, settings_asset_url: null,
  }} canManageConfig={canManageConfig} onSave={onSave} onReloadConfig={onReloadConfig}
    onRefreshAssembly={vi.fn()} />);
  return { onSave, requests, onReloadConfig };
}

it('separates runtime changes from saved permissions and confirms each elevation', async () => {
  const { onSave, requests } = settings(true);
  const runtime = screen.getByLabelText('Current runtime');
  const saved = screen.getByLabelText('Default permissions');
  await waitFor(() => expect(runtime).toHaveValue('read_only'));
  fireEvent.change(runtime, { target: {value: 'full_access'} });
  fireEvent.click(screen.getByRole('button', { name: 'Apply temporarily' }));
  expect(requests).toEqual(['GET /permissions']);
  fireEvent.click(screen.getByRole('button', {name: 'Enable Full Access'}));
  await waitFor(() => expect(requests).toEqual(['GET /permissions', 'PUT /permissions', 'GET /permissions']));
  expect(useSessionStore.getState().permissionPreset).toBe('full_access');
  expect(onSave).not.toHaveBeenCalled();
  expect(saved).toHaveValue('workspace_write');
  fireEvent.change(saved, { target: {value: 'full_access'} });
  fireEvent.click(screen.getByRole('button', { name: 'Save default' }));
  expect(onSave).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'Enable Full Access' }));
  await waitFor(() => expect(requests).toHaveLength(4));
  expect(onSave).toHaveBeenCalledWith('agistack.agent-runtime', {preset: 'full_access'});
  expect(requests.at(-1)).toBe('GET /permissions');
});

it.each([[false, true], [true, false]])('requires both capabilities to edit defaults', async (canChange, manage) => {
  settings(canChange, manage);
  const runtime = screen.getByLabelText('Current runtime');
  await waitFor(() => expect(runtime).toHaveValue('read_only'));
  expect(screen.getByLabelText('Default permissions')).toBeDisabled();
  if (canChange) expect(runtime).toBeEnabled();
  else expect(runtime).toBeDisabled();
});

it('requires reloading permission values after a lost acknowledgement', async () => {
  const { onSave, onReloadConfig } = settings(true);
  onSave.mockRejectedValueOnce(new Error('uncertain'));
  const saved = screen.getByLabelText('Default permissions');
  const runtime = screen.getByLabelText('Current runtime');
  await waitFor(() => expect(saved).toBeEnabled());
  fireEvent.change(runtime, { target: {value: 'workspace_write'} });
  fireEvent.change(saved, { target: {value: 'read_only'} });
  fireEvent.click(screen.getByRole('button', { name: 'Save default' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(/Change unconfirmed/);
  expect(saved).toBeDisabled();
  fireEvent.click(screen.getByRole('button', {name: 'Reload permissions'}));
  await waitFor(() => expect(saved).toBeEnabled());
  expect(runtime).toHaveValue('workspace_write');
  expect(saved).toHaveValue('read_only');
  expect(screen.getByRole('button', { name: 'Save default' })).toBeEnabled();
  expect(onReloadConfig).toHaveBeenCalledOnce();
  expect(onSave).toHaveBeenCalledOnce();
});
