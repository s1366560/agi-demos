import type { CloudConnectionStatusDto } from '@agistack/cloud-edge-contracts/generated/CloudConnectionStatusDto';
import type { DevicePresenceRequest } from '@agistack/cloud-edge-contracts/generated/DevicePresenceRequest';
import type { UserDeviceDto } from '@agistack/cloud-edge-contracts/generated/UserDeviceDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useCallback, useEffect, useRef } from 'react';

export function can(sdk: PluginUiSdk, operation: 'dispatch' | 'connect') {
  const principal = sdk.auth.getPrincipal();
  return !!principal && (principal.permissions.includes('*')
    || principal.permissions.includes(`${sdk.pluginId}:${operation}`));
}

export function account(sdk: PluginUiSdk) {
  const p = sdk.auth.getPrincipal();
  return JSON.stringify([p?.project_id, p?.tenant_id, p?.user_id, sdk.execution?.generation]);
}

export const post = (body: unknown): RequestInit => ({
  method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
});

export function canReach(status: CloudConnectionStatusDto) {
  return status.runtime_profile === 'cloud' || status.connected;
}

export function connectedDevices(devices: UserDeviceDto[], status: CloudConnectionStatusDto) {
  if (!canReach(status)) return [];
  return devices.filter(device => {
    if (device.status !== 'online' && device.status !== 'busy') return false;
    if (device.kind !== 'desktop' && device.kind !== 'headless') return false;
    if (device.device_id !== status.device_id) return true;
    return status.runtime_profile === 'desktop' && device.kind === 'desktop' && status.allow_remote_dispatch;
  });
}

export function available(devices: UserDeviceDto[], status: CloudConnectionStatusDto) {
  return connectedDevices(devices, status).filter(device =>
    Array.isArray(device.capabilities) && device.capabilities.includes('local_agent'));
}

export function deviceLabel(device: UserDeviceDto, status: CloudConnectionStatusDto | undefined, zh: boolean) {
  return device.device_id === status?.device_id
    ? zh ? '本机（经云端）' : 'This device via Cloud'
    : device.device_name;
}

// One browser tab has a stable non-credential identifier across view remounts.
let webId: string | undefined;
export function browserId() {
  if (!webId) {
    webId = 'web-' + crypto.randomUUID();
    try {
      const existing = sessionStorage.getItem('agistack.cloud-edge.web');
      if (existing && /^web-[a-f0-9-]{36}$/.test(existing)) webId = existing;
      else sessionStorage.setItem('agistack.cloud-edge.web', webId);
    } catch {
      // A browser with disabled persistence keeps its in-memory identity.
    }
  }
  return webId;
}

export function useWebPresence(sdk: PluginUiSdk, cloud: boolean) {
  const enabled = cloud && !!sdk.auth.getPrincipal() && can(sdk, 'connect');
  useEffect(() => {
    if (!enabled) return;
    const body: DevicePresenceRequest = {
      kind: 'web', device_id: browserId(), device_name: 'Web Browser',
      platform: 'web', arch: '', app_version: '', capabilities: [], workspaces: [],
    };
    const abort = new AbortController();
    let pending = false;
    const heartbeat = async () => {
      if (pending || !sdk.auth.getPrincipal() || !can(sdk, 'connect')) return;
      pending = true;
      try {
        await sdk.routes.fetch('/devices/presence', { ...post(body), signal: abort.signal });
      } catch {
        // Keep reading devices even when this tab cannot announce presence.
      } finally {
        pending = false;
      }
    };
    void heartbeat();
    const id = setInterval(heartbeat, 15000);
    return () => { clearInterval(id); abort.abort(); };
  }, [sdk, enabled]);
}

// Refreshes must not interrupt each other, an in-flight write or reconciliation
// after an unconfirmed write. Manual refresh remains available after an error.
export function useRefresh(refresh: () => Promise<void>, interval: number | null) {
  const generation = useRef(0);
  const pending = useRef<Promise<void> | undefined>(undefined);
  const poll = useCallback(() => {
    if (pending.current) return;
    const request = refresh();
    pending.current = request;
    void request.finally(() => {
      if (pending.current === request) pending.current = undefined;
    });
  }, [refresh]);
  useEffect(() => {
    poll();
    return () => {
      ++generation.current;
      pending.current = undefined;
    };
  }, [poll]);
  useEffect(() => {
    if (!interval) return;
    const id = setInterval(() => { if (!document.hidden) poll(); }, interval);
    return () => clearInterval(id);
  }, [poll, interval]);
  return generation;
}
