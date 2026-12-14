import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { HostAppShell } from '@/host/HostAppShell';
import { localeRuntime } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';
import { getHostAuthToken, HttpError, setHostAuthToken } from '@/services/httpBase';
import { SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';

const identity = {
  user_id: 'test-user', role: 'member', email: 'demo@example.invalid', tenant_id: 'demo',
};
const assembly = { views: [], slots: [], commands: [], active_plugins: [], settings_sections: [] };
const user = { ...identity, permissions: [], auth_method: 'jwt' };
const unauthorized = new HttpError(401, 'private server response');

function mountShell() {
  return render(<SlotRegistryProvider registry={new SlotRegistry()}><HostAppShell /></SlotRegistryProvider>);
}

describe('Cloud login on startup', () => {
  beforeEach(() => {
    vi.spyOn(hostApiClient, 'getHealth').mockResolvedValue({
      status: 'ok', profile: 'cloud', version: '0.2.0', active_capabilities: [], active_plugins: [],
    });
    vi.spyOn(hostApiClient, 'getPrincipal').mockRejectedValueOnce(unauthorized).mockResolvedValue(user);
    vi.spyOn(hostApiClient, 'getUiAssembly').mockRejectedValueOnce(unauthorized).mockResolvedValue(assembly);
  });
  afterEach(() => {
    cleanup();
    setHostAuthToken(null);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    localeRuntime.setLocale('en');
  });

  it('mounts the authenticated shell after a successful login and only uses an in-memory token', async () => {
    const fakeToken = crypto.randomUUID();
    const fakePassword = crypto.randomUUID();
    const write = vi.spyOn(Storage.prototype, 'setItem');
    const login = vi.spyOn(hostApiClient, 'login').mockResolvedValue({ ...identity, token: fakeToken });
    mountShell();
    await screen.findByRole('button', { name: 'Sign in' });
    expect(screen.queryByTestId('host-app-shell')).toBeNull();
    fireEvent.change(screen.getByTestId('host-login-email'), { target: { value: identity.email } });
    fireEvent.change(screen.getByTestId('host-login-password'), { target: { value: fakePassword } });
    fireEvent.change(screen.getByTestId('host-login-tenant'), { target: { value: ' demo ' } });
    fireEvent.click(screen.getByTestId('host-login-submit'));
    expect(await screen.findByTestId('host-app-shell')).toBeVisible();
    expect(login).toHaveBeenCalledExactlyOnceWith({
      email: identity.email, password: fakePassword, tenant_id: 'demo',
    });
    expect(hostApiClient.getUiAssembly).toHaveBeenCalledTimes(2);
    expect(hostApiClient.getPrincipal).toHaveBeenCalledTimes(2);
    expect(getHostAuthToken()).toBe(fakeToken);
    expect(write.mock.calls.some(([, value]) => value.includes(fakeToken) || value.includes(fakePassword))).toBe(false);
  });

  it('supports Chinese, omits a blank tenant and never displays the failed response', async () => {
    localeRuntime.setLocale('zh-CN');
    const login = vi.spyOn(hostApiClient, 'login').mockRejectedValue(unauthorized);
    mountShell();
    await screen.findByRole('button', { name: '登录' });
    fireEvent.change(screen.getByTestId('host-login-email'), { target: { value: identity.email } });
    const password = screen.getByTestId('host-login-password');
    fireEvent.change(password, { target: { value: crypto.randomUUID() } });
    fireEvent.click(screen.getByTestId('host-login-submit'));
    expect(await screen.findByRole('alert')).not.toHaveTextContent('private server response');
    expect(login.mock.calls[0][0].tenant_id).toBeNull();
    expect(password).toHaveValue('');
    expect(getHostAuthToken()).toBeNull();
    expect(screen.queryByTestId('host-app-shell')).toBeNull();
  });

  it('rolls back the token if the authenticated assembly still fails', async () => {
    vi.mocked(hostApiClient.getUiAssembly).mockRejectedValue(unauthorized);
    vi.spyOn(hostApiClient, 'login').mockResolvedValue({ ...identity, token: crypto.randomUUID() });
    mountShell();
    fireEvent.submit(await screen.findByTestId('host-login'));
    await screen.findByRole('alert');
    expect(getHostAuthToken()).toBeNull();
    expect(screen.queryByTestId('host-app-shell')).toBeNull();
  });

  it('keeps the token and waits for identity when the assembly recovers first', async () => {
    vi.mocked(hostApiClient.getPrincipal).mockRejectedValueOnce(new TypeError('offline'));
    const token = crypto.randomUUID();
    vi.spyOn(hostApiClient, 'login').mockResolvedValue({ ...identity, token });
    mountShell();
    fireEvent.submit(await screen.findByTestId('host-login'));
    const retry = await screen.findByRole('button', {name: 'Retry'});
    expect(screen.queryByTestId('host-app-shell')).toBeNull();
    expect(screen.queryByTestId('host-login')).toBeNull();
    expect(screen.getByText('Identity')).toBeVisible();
    expect(getHostAuthToken()).toBe(token);
    fireEvent.click(retry);
    expect(await screen.findByTestId('host-app-shell')).toBeVisible();
    expect(hostApiClient.login).toHaveBeenCalledTimes(1);
  });

  it('never offers bearer login as a fallback for missing Desktop IPC authorization', async () => {
    vi.stubGlobal('agistackDesktop', {});
    const login = vi.spyOn(hostApiClient, 'login');
    mountShell();
    const retry = await screen.findByRole('button', {name:'Retry'});
    expect(screen.queryByTestId('host-login')).toBeNull();
    fireEvent.click(retry);
    await waitFor(() => expect(screen.getByTestId('host-app-shell')).toBeVisible());
    expect(login).not.toHaveBeenCalled();
  });
});
