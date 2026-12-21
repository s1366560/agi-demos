import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { SchemaSettingsRenderer } from '@/host/SchemaSettingsRenderer';
import { hostApiClient } from '@/services/hostApiClient';
import { HttpError } from '@/services/httpBase';

const initial = {
  pluginId: 'demo.settings',
  pluginName: 'Example',
  schema: { properties: { label: { type: 'string' }, api_key: { type: 'string' }, limit: { type: 'number' } } },
  uiSchema: {}, secretFields: ['api_key'],
  value: { label: 'previous', limit: 1, api_key: '[REDACTED]' },
  revision: 1,
};

describe('versioned settings recovery', () => {
  afterEach(() => { vi.restoreAllMocks(); });

  it('never carries a stored or typed secret to a different scope, including after a merge', async () => {
    const onSave = vi.fn().mockRejectedValue(new HttpError(409, ''));
    const schema = { properties: { ...initial.schema.properties,
      api_key: { type: 'string', title: 'Access key', 'x-secret-scope': ['label'] } } };
    vi.spyOn(hostApiClient, 'getPluginConfigVersioned').mockResolvedValue({
      plugin_id: initial.pluginId, config: { ...initial.value, label: 'remote' }, revision: 2, patchRevision: 8,
    });
    render(<SchemaSettingsRenderer {...initial} schema={schema} patchRevision={6} onSave={onSave} />);
    const save = screen.getByRole('button', { name: 'Save Settings' });
    const label = screen.getByLabelText('label');
    const key = screen.getByLabelText('Access key');
    fireEvent.change(label, { target: { value: 'new' } });
    expect(save).toBeDisabled();
    expect(screen.getByRole('alert')).toHaveTextContent('Access key');
    fireEvent.change(label, { target: { value: 'previous' } });
    fireEvent.change(key, { target: { value: 'typed' } });
    expect(save).toBeEnabled();
    fireEvent.change(label, { target: { value: 'other' } });
    expect(save).toBeDisabled();
    fireEvent.change(label, { target: { value: 'previous' } });
    fireEvent.click(save);
    fireEvent.click(await screen.findByText('Merge my edits with latest'));
    await screen.findByDisplayValue('remote');
    expect(save).toBeDisabled();
    fireEvent.change(key, { target: { value: '' } });
    expect(save).toBeEnabled();
    expect(onSave).toHaveBeenCalledOnce();
  });

  it('checks privileged values against the reloaded base after a conflict', async () => {
    const onSave = vi.fn().mockRejectedValue(new HttpError(409, ''));
    vi.spyOn(hostApiClient, 'getPluginConfigVersioned').mockResolvedValue({
      plugin_id: initial.pluginId, config: { ...initial.value, label: 'restricted' }, revision: 2, patchRevision: 7,
    });
    render(<SchemaSettingsRenderer {...initial} uiSchema={{ label: { confirm_value: 'previous' } }}
      patchRevision={6} onSave={onSave} />);
    const save = screen.getByRole('button', { name: 'Save Settings' });
    fireEvent.change(screen.getByLabelText('label'), { target: { value: 'edit' } });
    fireEvent.click(save);
    fireEvent.click(await screen.findByText('Discard edits and reload'));
    fireEvent.change(await screen.findByDisplayValue('restricted'), { target: { value: 'previous' } });
    fireEvent.click(save);
    expect(screen.getByRole('dialog', { name: 'Confirm sensitive setting change' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(onSave).toHaveBeenCalledOnce();
  });

  it('distinguishes malformed replies from invalid local JSON and verifies both revisions', async () => {
    const onSave = vi.fn().mockRejectedValue(new SyntaxError('truncated response'));
    render(<SchemaSettingsRenderer {...initial} schema={null} patchRevision={6} onSave={onSave} />);
    const save = screen.getByRole('button', { name: 'Save Settings' });
    const raw = screen.getByRole('textbox');
    fireEvent.change(raw, { target: { value: '{' } });
    fireEvent.click(save);
    expect(await screen.findByRole('alert')).toHaveTextContent('Enter a valid JSON');
    expect(onSave).not.toHaveBeenCalled();
    fireEvent.change(raw, { target: { value: '{"label":"edited"}' } });
    fireEvent.click(save);
    expect(await screen.findByRole('alert')).toHaveTextContent('Save status is unconfirmed');
    expect(save).toBeDisabled();
    vi.spyOn(hostApiClient, 'getPluginConfigVersioned').mockResolvedValue({
      plugin_id: initial.pluginId, config: initial.value, revision: 2,
    });
    fireEvent.click(screen.getByText('Discard edits and reload'));
    await waitFor(() => expect(raw).toBeEnabled());
    expect(save).toBeDisabled();
    expect(raw).toHaveValue('{"label":"edited"}');
  });

  it('preserves edits through refresh and requires reconciliation before a conflicting save', async () => {
    const onSave = vi.fn().mockRejectedValueOnce(new HttpError(409, '{"error":"private"}'))
      .mockResolvedValue({ config: { ...initial.value, label: 'mine', limit: 2 }, applied: true, revision: 3 });
    const next = { ...initial, revision: 2, value: { ...initial.value, limit: 2 } };
    const view = render(<SchemaSettingsRenderer {...initial} onSave={onSave} />);
    fireEvent.change(screen.getByLabelText('label'), { target: { value: 'mine' } });
    view.rerender(<SchemaSettingsRenderer {...next} onSave={onSave} />);
    expect(screen.getByLabelText('label')).toHaveValue('mine');
    fireEvent.click(screen.getByRole('button', { name: 'Save Settings' }));
    expect(onSave).toHaveBeenCalledWith(initial.pluginId, { ...initial.value, label: 'mine' }, 1, undefined);
    expect(await screen.findByRole('alert')).not.toHaveTextContent('private');
    expect(screen.getByRole('button', { name: 'Save Settings' })).toBeDisabled();
    vi.spyOn(hostApiClient, 'getPluginConfigVersioned').mockResolvedValue({
      plugin_id: initial.pluginId, config: next.value, revision: 2,
    });
    fireEvent.click(screen.getByRole('button', { name: 'Merge my edits with latest' }));
    await waitFor(() => expect(screen.getByLabelText('limit')).toHaveValue(2));
    expect(onSave).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole('button', { name: 'Save Settings' }));
    await waitFor(() => expect(onSave).toHaveBeenLastCalledWith(initial.pluginId, { ...next.value, label: 'mine' }, 2, undefined));
    expect(await screen.findByRole('status')).toHaveTextContent('Saved');
  });

  it('does not claim immediate activation or retain a submitted secret on success', async () => {
    const onSave = vi.fn().mockResolvedValue({ config: initial.value, applied: false, revision: 2 });
    render(<SchemaSettingsRenderer {...initial} onSave={onSave} />);
    fireEvent.change(screen.getByLabelText('api_key'), { target: { value: 'local-only-example' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save Settings' }));
    expect(await screen.findByRole('status')).toHaveTextContent(/activated/);
    expect(screen.getByLabelText('api_key')).toHaveValue('[REDACTED]');
    expect(localStorage.getItem('demo.settings')).toBeNull();
  });
});
