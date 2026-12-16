import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { HostSecurityAdminPanel } from './HostSecurityAdminPanel';
import { hostApiClient } from '@/services/hostApiClient';
import type { MembershipDto } from '@/generated/MembershipDto';

const principal = {
  user_id: 'admin', tenant_id: 'first', role: 'admin', permissions: [], email: 'example@test.local', auth_method: 'jwt',
};

describe('Host administration scope', () => {
  beforeEach(() => {
    vi.spyOn(hostApiClient, 'listUsers').mockResolvedValue([]);
    vi.spyOn(hostApiClient, 'listPermissionCatalog').mockResolvedValue([]);
  });
  afterEach(() => { vi.restoreAllMocks(); });

  it('creates users in the authenticated tenant without tenant administration', async () => {
    const tenants = vi.spyOn(hostApiClient, 'listTenants');
    const create = vi.spyOn(hostApiClient, 'createUser').mockResolvedValue({
      id: 'member', display_name: '', email: 'member@test.local', created_at_ms: 0,
    });
    render(<HostSecurityAdminPanel principal={principal} access={{ can_manage_users: true }} />);
    fireEvent.change(screen.getByLabelText('User email'), { target: { value: 'member@test.local' } });
    fireEvent.change(screen.getByLabelText('User password'), { target: { value: 'fixture' } });
    fireEvent.click(screen.getByText('Create User'));
    await waitFor(() => expect(create).toHaveBeenCalledWith(expect.objectContaining({ tenant_id: 'first' })));
    expect(tenants).not.toHaveBeenCalled();
  });

  it('drops pending role assignments and ignores a late membership response after switching tenants', async () => {
    vi.spyOn(hostApiClient, 'listTenants').mockResolvedValue(
      ['first', 'second'].map(id => ({ id, name: id, created_at_ms: 0 })));
    vi.spyOn(hostApiClient, 'listApiKeys').mockResolvedValue([]);
    let finish!: (members: MembershipDto[]) => void;
    const member = (id: string) => ({
      tenant_id: id, user_id: id, email: id + '@test.local', role: 'member', created_at_ms: 0,
    });
    const read = vi.spyOn(hostApiClient, 'listTenantMembers').mockImplementation(id =>
      id === 'first' ? new Promise(r => { finish = r; }) : Promise.resolve([member(id)]));
    render(<HostSecurityAdminPanel principal={principal} access={{ can_admin_tenants: true }} />);
    await waitFor(() => expect(read).toHaveBeenCalledWith('first'));
    fireEvent.change(screen.getByLabelText('Member user ID'), { target: { value: 'draft' } });
    fireEvent.click(await screen.findByText('second (second)'));
    await screen.findByText(/second@test.local/);
    await act(async () => finish([member('first')]));
    expect(screen.getByLabelText('Member user ID')).toHaveValue('');
    expect(screen.queryByText(/first@test.local/)).toBeNull();
    expect(screen.getByText(/second@test.local/)).toBeVisible();
  });
});
