import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { hostApiClient } from '@/services/hostApiClient';
import { HostSecurityAdminPanel } from './HostSecurityAdminPanel';
import { HostEventRouteInspector } from './HostEventRouteInspector';

afterEach(() => {
  vi.restoreAllMocks();
});

it('retries incomplete administration data without resubmitting a user change', async () => {
  vi.spyOn(hostApiClient, 'listUsers')
    .mockRejectedValueOnce(new Error('internal exception'))
    .mockResolvedValue([]);
  vi.spyOn(hostApiClient, 'listPermissionCatalog').mockResolvedValue([]);
  const create = vi.spyOn(hostApiClient, 'createUser').mockRejectedValue(new Error('sensitive detail'));
  render(
    <HostSecurityAdminPanel
      principal={{
        user_id: 'a',
        tenant_id: 'a',
        role: 'admin',
        permissions: [],
        email: 'admin@test.local',
        auth_method: 'jwt',
      }}
      access={{ can_manage_users: true }}
    />,
  );
  expect(await screen.findByRole('alert')).toHaveTextContent(/administration data/);
  fireEvent.change(screen.getByLabelText('User email'), { target: { value: 'test@example.test' } });
  fireEvent.change(screen.getByLabelText('User password'), { target: { value: 'fixture' } });
  fireEvent.click(screen.getByText('Create User'));
  await screen.findByText(/Change unconfirmed/);
  fireEvent.click(screen.getByText('Retry'));
  await waitFor(() => expect(screen.queryByText(/administration data/)).toBeNull());
  expect(screen.getByRole('alert')).toHaveTextContent(/Change unconfirmed/);
  expect(screen.queryByText(/internal exception|sensitive detail/)).toBeNull();
  expect(create).toHaveBeenCalledTimes(1);
});

it('distinguishes invalid JSON from a lost publish receipt without leaking the payload', async () => {
  const publish = vi.spyOn(hostApiClient, 'publishEvent').mockRejectedValue(new Error('internal exception'));
  render(<HostEventRouteInspector access={{ can_publish_events: true }} />);
  const field = screen.getByLabelText('Event JSON payload');
  fireEvent.change(field, { target: { value: '[]' } });
  fireEvent.click(screen.getByText('Publish Event'));
  await screen.findByText(/valid JSON object/);
  expect(publish).not.toHaveBeenCalled();
  fireEvent.change(field, { target: { value: '{}' } });
  fireEvent.click(screen.getByText('Publish Event'));
  await screen.findByText(/Publication unconfirmed/);
  fireEvent.click(screen.getByText('Mark as checked'));
  expect(screen.queryByRole('alert')).toBeNull();
  expect(screen.queryByText(/internal exception/)).toBeNull();
  expect(publish).toHaveBeenCalledTimes(1);
});
