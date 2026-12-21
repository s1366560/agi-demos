import { InlineIssues } from './notifications/InlineIssues';
import { usePanel } from './notifications/panels';
import type { Access } from './settings/catalog';
import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Building2, KeyRound, Plus, RefreshCw, Shield, Trash2, Users } from 'lucide-react';

import { hostApiClient } from '@/services/hostApiClient';

import type { ApiKeySummaryDto } from '@/generated/ApiKeySummaryDto';
import type { MembershipDto } from '@/generated/MembershipDto';
import type { PermissionCatalogDto } from '@/generated/PermissionCatalogDto';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { SecurityAuditDto } from '@/generated/SecurityAuditDto';
import type { TenantDto } from '@/generated/TenantDto';
import type { UserDto } from '@/generated/UserDto';

type SecuritySubTab = 'tenants' | 'users' | 'keys' | 'permissions' | 'audit';

/**
 * Pure Host Security, Tenant, User, RBAC, and API Key Admin Console (Responsibility #5).
 */
export function HostSecurityAdminPanel({ access, principal }: { access: Access; principal: PrincipalDto | null }): React.JSX.Element {
  const [subTab, setSubTab] = useState<SecuritySubTab>(access.can_admin_tenants ? 'tenants' : 'users');
  const request = useRef(0);
  const [refreshMembers, setRefreshMembers] = useState(0);
  const [tenants, setTenants] = useState<TenantDto[]>([]);
  const [selectedTenant, setSelectedTenant] = useState(principal?.tenant_id ?? '');
  const [members, setMembers] = useState<MembershipDto[]>([]);
  const [users, setUsers] = useState<UserDto[]>([]);
  const [apiKeys, setApiKeys] = useState<ApiKeySummaryDto[]>([]);
  const [catalog, setCatalog] = useState<PermissionCatalogDto[]>([]);
  const [audit, setAudit] = useState<SecurityAuditDto[]>([]);

  const [newTenantId, setNewTenantId] = useState('');
  const [newTenantName, setNewTenantName] = useState('');
  const [newUserEmail, setNewUserEmail] = useState('');
  const [newUserName, setNewUserName] = useState('');
  const [newUserPass, setNewUserPass] = useState('');
  const [memberUserId, setMemberUserId] = useState('');
  const [memberRole, setMemberRole] = useState('member');
  const [newKeyLabel, setNewKeyLabel] = useState('');
  const [newKeyRole, setNewKeyRole] = useState('member');
  const [mintedSecret, setMintedSecret] = useState<string | null>(null);
  const panel = usePanel('settings:security');

  const loadAll = useCallback(async () => {
    const id = ++request.current;
    const results = await Promise.allSettled([
      !access.can_admin_tenants ? [] : hostApiClient.listTenants(),
      !access.can_manage_users ? [] : hostApiClient.listUsers(),
      !access.can_admin_tenants ? [] : hostApiClient.listApiKeys(),
      hostApiClient.listPermissionCatalog(),
      !access.can_inspect_events ? [] : hostApiClient.listSecurityAudit(100),
    ]);
    if (id !== request.current) return;
    if (results.some(r => r.status === 'rejected')) panel.report('read','notice.adminRead');
    else panel.resolve('read');
    setTenants(results[0].status === 'fulfilled' ? results[0].value : []);
    setUsers(results[1].status === 'fulfilled' ? results[1].value : []);
    setApiKeys(results[2].status === 'fulfilled' ? results[2].value : []);
    setCatalog(results[3].status === 'fulfilled' ? results[3].value : []);
    setAudit(results[4].status === 'fulfilled' ? results[4].value : []);
    setRefreshMembers(count => count + 1);
  }, [access, panel]);

  useEffect(() => {
    void loadAll();
    return () => { request.current++; };
  }, [loadAll]);

  useEffect(() => {
    if (!access.can_admin_tenants || !selectedTenant || !refreshMembers) return;
    let active = true;
    void hostApiClient.listTenantMembers(selectedTenant).then(items => {
      if (!active) return;
      setMembers(items.filter(item => item.tenant_id === selectedTenant));
      panel.resolve('members');
    }).catch(() => { if (active) {
      setMembers([]);
      panel.report('members','notice.membersRead');
    } });
    return () => { active = false; };
  }, [access.can_admin_tenants, refreshMembers, selectedTenant, panel]);

  const switchTenant = (id: string) => {
    if (selectedTenant === id) return;
    panel.resolve('members','removed');
    setSelectedTenant(id);
    setMembers([]);
    setMemberUserId('');
    setMemberRole('member');
    setNewUserEmail('');
    setNewUserName('');
    setNewUserPass('');
  };

  const handleCreateTenant = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!newTenantId.trim() || !newTenantName.trim()) return;
    try {
      await hostApiClient.createTenant({ id: newTenantId.trim(), name: newTenantName.trim() });
      setNewTenantId('');
      setNewTenantName('');
      await loadAll();
    } catch {
      panel.report('tenant','notice.checkChange');
    }
  };

  const handleCreateUser = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!selectedTenant || !newUserEmail.trim() || !newUserPass.trim()) return;
    try {
      await hostApiClient.createUser({
        email: newUserEmail.trim(),
        display_name: newUserName.trim() || newUserEmail.trim(),
        password: newUserPass,
        tenant_id: selectedTenant,
        role: 'member',
      });
      setNewUserEmail('');
      setNewUserName('');
      setNewUserPass('');
      await loadAll();
    } catch {
      panel.report('user','notice.checkChange');
    }
  };

  const handleAssignMember = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!selectedTenant || !memberUserId.trim()) return;
    try {
      await hostApiClient.assignTenantMembership(selectedTenant, {
        user_id: memberUserId.trim(),
        role: memberRole,
      });
      setMemberUserId('');
      await loadAll();
    } catch {
      panel.report('assignment','notice.checkChange');
    }
  };

  const handleMintKey = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!newKeyLabel.trim()) return;
    try {
      const minted = await hostApiClient.mintApiKey({
        label: newKeyLabel.trim(),
        role: newKeyRole,
      });
      setMintedSecret(minted.plaintext_key);
      setNewKeyLabel('');
      await loadAll();
    } catch {
      panel.report('key','notice.checkChange');
    }
  };

  return (
    <div
      data-testid="host-security-admin"
      style={{ display: 'flex', flexDirection: 'column', gap: 14 }}
    >
      <div
        style={{
          display: 'flex',
          justifyContent: 'space-between',
          alignItems: 'center',
          gap: 8,
          flexWrap: 'wrap',
        }}
      >
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, fontWeight: 600 }}>
          <Shield size={16} />
          Host Security, Tenants &amp; RBAC
        </span>
        <div style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
          {principal && (
            <span className="pill ok mono" style={{ fontSize: 11 }}>
              {principal.user_id}@{principal.tenant_id} ({principal.role})
            </span>
          )}
          <button type="button" className="btn ghost sm" onClick={() => void loadAll()}>
            <RefreshCw size={12} />
            Refresh
          </button>
        </div>
      </div>

      <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
        {(
          [
            ['tenants', `Tenants (${tenants.length})`],
            ['users', `Users (${users.length})`],
            ['keys', `API Keys (${apiKeys.length})`],
            ['permissions', `RBAC Catalog (${catalog.length})`],
            ['audit', `Security Audit (${audit.length})`],
          ] as const
        ).filter(([id]) => id === 'permissions' || (id === 'users'
          ? access.can_manage_users : id === 'audit' ? access.can_inspect_events : access.can_admin_tenants)).map(([id, label]) => (
          <button
            key={id}
            type="button"
            className={`btn sm ${subTab === id ? 'primary' : 'ghost'}`}
            onClick={() => setSubTab(id)}
          >
            {label}
          </button>
        ))}
      </div>

      <InlineIssues panel={panel} reload={() => void loadAll()} />

      {subTab === 'tenants' && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
          {access.can_create_tenants && <form
            className="card"
            onSubmit={(e) => void handleCreateTenant(e)}
            style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}
          >
            <Building2 size={14} />
            <input
              aria-label="New tenant ID"
              className="text-input mono"
              placeholder="tenant-slug"
              value={newTenantId}
              onChange={(e) => setNewTenantId(e.target.value)}
            />
            <input
              aria-label="New tenant name"
              className="text-input"
              placeholder="Organization Name"
              value={newTenantName}
              onChange={(e) => setNewTenantName(e.target.value)}
            />
            <button type="submit" className="btn primary sm">
              <Plus size={12} />
              Create Tenant
            </button>
          </form>}

          <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <div className="card-title">Tenants &amp; Memberships</div>
            <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
              {tenants.map((t) => (
                <button
                  key={t.id}
                  type="button"
                  className={`btn sm ${selectedTenant === t.id ? 'primary' : 'ghost'}`}
                  onClick={() => switchTenant(t.id)}
                >
                  {t.name} ({t.id})
                </button>
              ))}
            </div>
            <form
              onSubmit={(e) => void handleAssignMember(e)}
              style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginTop: 6 }}
            >
              <input
                aria-label="Member user ID"
                className="text-input mono"
                placeholder="user_id"
                value={memberUserId}
                onChange={(e) => setMemberUserId(e.target.value)}
              />
              <select
                aria-label="Member role"
                className="select-input"
                value={memberRole}
                onChange={(e) => setMemberRole(e.target.value)}
              >
                {(access.can_create_tenants || principal?.role === 'owner') && <option value="owner">owner</option>}
                <option value="admin">admin</option>
                <option value="member">member</option>
                <option value="viewer">viewer</option>
              </select>
              <button type="submit" className="btn sm">
                Assign Role
              </button>
            </form>
            <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
              {members.map((m) => (
                <div
                  key={`${m.tenant_id}:${m.user_id}`}
                  style={{ display: 'flex', justifyContent: 'space-between', fontSize: 12 }}
                >
                  <span className="mono">
                    {m.user_id} ({m.email})
                  </span>
                  <span className="pill">{m.role}</span>
                </div>
              ))}
            </div>
          </div>
        </div>
      )}

      {subTab === 'users' && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
          <form
            className="card"
            onSubmit={(e) => void handleCreateUser(e)}
            style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}
          >
            <Users size={14} /><span className="mono">{selectedTenant}</span>
            <input
              aria-label="User email"
              className="text-input"
              placeholder="alice@example.com"
              value={newUserEmail}
              onChange={(e) => setNewUserEmail(e.target.value)}
            />
            <input
              aria-label="User display name"
              className="text-input"
              placeholder="Display Name"
              value={newUserName}
              onChange={(e) => setNewUserName(e.target.value)}
            />
            <input
              aria-label="User password"
              type="password"
              className="text-input"
              placeholder="Password"
              value={newUserPass}
              onChange={(e) => setNewUserPass(e.target.value)}
            />
            <button type="submit" className="btn primary sm">
              <Plus size={12} />
              Create User
            </button>
          </form>
          <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            <div className="card-title">Registered Users</div>
            {users.map((u) => (
              <div
                key={u.id}
                style={{ display: 'flex', justifyContent: 'space-between', fontSize: 12 }}
              >
                <span>
                  {u.display_name}{' '}
                  <span className="mono" style={{ color: 'var(--text-muted)' }}>
                    ({u.email})
                  </span>
                </span>
                <span className="pill mono">{u.id}</span>
              </div>
            ))}
          </div>
        </div>
      )}

      {subTab === 'keys' && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
          <form
            className="card"
            onSubmit={(e) => void handleMintKey(e)}
            style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}
          >
            <KeyRound size={14} />
            <input
              aria-label="API key label"
              className="text-input"
              placeholder="CI Automation Key"
              value={newKeyLabel}
              onChange={(e) => setNewKeyLabel(e.target.value)}
            />
            <select
              aria-label="API key role"
              className="select-input"
              value={newKeyRole}
              onChange={(e) => setNewKeyRole(e.target.value)}
            >
              {(access.can_create_tenants || principal?.role === 'owner') && <option value="owner">owner</option>}
              <option value="admin">admin</option>
              <option value="member">member</option>
              <option value="viewer">viewer</option>
            </select>
            <button type="submit" className="btn primary sm">
              Mint as_sk_ Key
            </button>
          </form>
          {mintedSecret && (
            <div className="card" data-testid="minted-api-key">
              <div className="card-title">Copy Once (Plaintext API Key)</div>
              <code className="mono" style={{ fontSize: 12, wordBreak: 'break-all' }}>
                {mintedSecret}
              </code>
            </div>
          )}
          <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            <div className="card-title">Active Scoped API Keys</div>
            {apiKeys.map((k) => (
              <div
                key={k.id}
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                  fontSize: 12,
                }}
              >
                <span>
                  {k.label}{' '}
                  <span className="mono" style={{ color: 'var(--text-muted)' }}>
                    {k.key_prefix}... ({k.role})
                  </span>
                </span>
                <button
                  type="button"
                  className="btn ghost sm"
                  onClick={() => void hostApiClient.revokeApiKey(k.id).then(loadAll)
                    .catch(() => panel.report('revoke','notice.checkChange'))}
                >
                  <Trash2 size={12} />
                  Revoke
                </button>
              </div>
            ))}
          </div>
        </div>
      )}

      {subTab === 'permissions' && (
        <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
          <div className="card-title">Open RBAC Permission Catalog (Host + Active Plugins)</div>
          {catalog.map((p) => (
            <div
              key={p.id}
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                alignItems: 'center',
                gap: 8,
                fontSize: 12,
                borderBottom: '1px solid var(--border-subtle)',
                paddingBottom: 6,
              }}
            >
              <div>
                <div className="mono" style={{ fontWeight: 600 }}>
                  {p.id}
                </div>
                <div style={{ color: 'var(--text-muted)' }}>{p.description}</div>
              </div>
              <div style={{ display: 'flex', gap: 4, flexWrap: 'wrap' }}>
                <span className="pill mono">{p.owner}</span>
                {p.default_roles.map((r) => (
                  <span key={r} className="pill ok">
                    {r}
                  </span>
                ))}
              </div>
            </div>
          ))}
        </div>
      )}

      {subTab === 'audit' && (
        <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <div className="card-title">Fail-Closed Capability Security Audit</div>
          {audit.length === 0 ? (
            <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              No capability audit events recorded yet.
            </div>
          ) : (
            audit.map((a) => (
              <div
                key={a.seq}
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  gap: 8,
                  fontSize: 12,
                  borderBottom: '1px solid var(--border-subtle)',
                  paddingBottom: 4,
                }}
              >
                <span className="mono">
                  #{a.seq} [{a.plugin_id}] {a.capability}
                </span>
                <span className={a.allowed ? 'pill ok' : 'pill err'}>
                  {a.allowed ? 'ALLOW' : `DENY: ${a.reason}`}
                </span>
              </div>
            ))
          )}
        </div>
      )}
    </div>
  );
}
