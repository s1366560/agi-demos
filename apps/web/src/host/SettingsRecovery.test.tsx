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

  it('preserves edits through refresh and requires reconciliation before a conflicting save', async () => {
    const onSave = vi.fn().mockRejectedValueOnce(new HttpError(409, '{"error":"private"}'))
      .mockResolvedValue({ config: { ...initial.value, label: 'mine', limit: 2 }, applied: true, revision: 3 });
    const next = { ...initial, revision: 2, value: { ...initial.value, limit: 2 } };
    const view = render(<SchemaSettingsRenderer {...initial} onSave={onSave} />);
    fireEvent.change(screen.getByLabelText('label'), { target: { value: 'mine' } });
    view.rerender(<SchemaSettingsRenderer {...next} onSave={onSave} />);
    expect(screen.getByLabelText('label')).toHaveValue('mine');
    fireEvent.click(screen.getByRole('button', { name: 'Save Settings' }));
    expect(onSave).toHaveBeenCalledWith(initial.pluginId, { ...initial.value, label: 'mine' }, 1);
    expect(await screen.findByRole('alert')).not.toHaveTextContent('private');
    expect(screen.getByRole('button', { name: 'Save Settings' })).toBeDisabled();
    vi.spyOn(hostApiClient, 'getPluginConfigVersioned').mockResolvedValue({
      plugin_id: initial.pluginId, config: next.value, revision: 2,
    });
    fireEvent.click(screen.getByRole('button', { name: 'Merge my edits with latest' }));
    await waitFor(() => expect(screen.getByLabelText('limit')).toHaveValue(2));
    expect(onSave).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole('button', { name: 'Save Settings' }));
    await waitFor(() => expect(onSave).toHaveBeenLastCalledWith(initial.pluginId, { ...next.value, label: 'mine' }, 2));
    expect(await screen.findByRole('status')).toHaveTextContent('Saved live');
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
