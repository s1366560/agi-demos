import React, { useState } from 'react';
import { ShieldAlert, ShieldCheck } from 'lucide-react';

import { useI18n } from '@/i18n/localeRuntime';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import type { PluginInstallRequestDto } from '@/generated/PluginInstallRequestDto';
import type { PluginUpdateRequestDto } from '@/generated/PluginUpdateRequestDto';

export type InstallPlugin = (request: PluginInstallRequestDto) => Promise<void>;
export type UpdatePlugin = (pluginId: string, request?: PluginUpdateRequestDto) => Promise<void>;
export type ReviewMode = 'install' | 'update' | 'reinstall';

function verified(report: PluginInspectDto): boolean {
  return report.trusted === true && Boolean(report.signer_key_id?.trim());
}

export function PluginPublisher({ report }: { report: PluginInspectDto }): React.JSX.Element {
  const { t } = useI18n();
  const trusted = verified(report);
  const key = report.signer_key_id?.trim();
  return (
    <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, alignItems: 'center' }}>
      <span className={trusted ? 'pill ok' : 'pill'}>
        {trusted ? <ShieldCheck size={13} /> : <ShieldAlert size={13} />}
        {t(trusted ? 'plugin.trustedPublisher' : key ? 'plugin.untrustedPublisher' : 'plugin.unsigned')}
      </span>
      {key && <code style={{ overflowWrap: 'anywhere' }}>{key}</code>}
    </div>
  );
}

export function PluginInstallReview({
  report,
  spec,
  profile,
  mode = 'install',
  onInstall,
  onUpdate,
  onCancel,
}: {
  report: PluginInspectDto;
  spec: string;
  profile: string | undefined;
  mode?: ReviewMode;
  onInstall: InstallPlugin;
  onUpdate?: UpdatePlugin;
  onCancel?: () => void;
}): React.JSX.Element {
  const { t } = useI18n();
  const localMarket = spec.startsWith('local-market:');
  const incompatible = report.compatibility.state === 'incompatible';
  const needsTrust = report.requires_publisher_trust !== false && !verified(report);
  const missingDigest = (localMarket || report.requires_publisher_trust !== false) &&
    !/^[a-f0-9]{64}$/.test(report.package_sha256 ?? '');
  const local = profile === 'desktop' || profile === 'headless';
  const [acceptCompatibility, setAcceptCompatibility] = useState(false);
  const [acceptDevelopment, setAcceptDevelopment] = useState(false);
  const [approvedMigration, setApprovedMigration] = useState<string | null>(null);
  const moduleMigration = report.ui_module_migration;
  const migration = moduleMigration ?? report.session_document_migration;
  const validMigration = !(moduleMigration && report.session_document_migration) && report.installed && verified(report) &&
    /^[a-f0-9]{64}$/.test(report.package_sha256 ?? '') && /^[a-f0-9]{64}$/.test(migration ?? '');
  const [reason, setReason] = useState('');
  const [busy, setBusy] = useState(false);
  const blocked =
    busy ||
    missingDigest ||
    (migration !== undefined && (!validMigration || approvedMigration !== migration)) ||
    !report.entries_valid ||
    (incompatible && !acceptCompatibility) ||
    (needsTrust && (!local || !acceptDevelopment));

  const addedPerms = report.added_permissions ?? [];
  const removedPerms = report.removed_permissions ?? [];

  async function submit() {
    if (blocked) return;
    setBusy(true);
    try {
      const approval = migration && approvedMigration === migration
        ? moduleMigration ? { ui_module_migration: migration } : { session_document_migration: migration }
        : {};
      if (mode !== 'install' && onUpdate) {
        await onUpdate(report.id, {
          ...approval,
          target_version: report.version,
          ...(localMarket ? { local_spec: spec } : {}),
          allow_incompatible: acceptCompatibility,
          accept_risk: acceptCompatibility || acceptDevelopment,
          risk_reason: reason.trim() || undefined,
          allow_downgrade: false,
          force: localMarket && mode === 'reinstall',
          ...(report.package_sha256 ? { expected_sha256: report.package_sha256 } : {}),
        });
      } else {
        await onInstall({
          ...approval,
          spec,
          allow_incompatible: acceptCompatibility,
          accept_risk: acceptCompatibility || acceptDevelopment,
          risk_reason: reason.trim() || null,
          ...(report.package_sha256 ? { expected_sha256: report.package_sha256 } : {}),
        });
      }
    } finally {
      setBusy(false);
    }
  }

  const actionLabel = t(`plugin.action.${mode}`);

  return (
    <div
      style={{ display: 'grid', gap: 10 }}
      data-testid={incompatible ? 'compat-risk-confirm' : undefined}
    >
      <PluginPublisher report={report} />
      {report.installed && report.installed_version && (
        <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
          {t('plugin.versionChange')} <code className="mono">v{report.installed_version}</code> -&gt;{' '}
          <code className="mono">v{report.version}</code>
        </div>
      )}
      {(addedPerms.length > 0 || removedPerms.length > 0) && (
        <div
          style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}
          data-testid="permission-diff-summary"
        >
          {addedPerms.map((p) => (
            <span key={`add-${p}`} className="pill err mono">
              + {p}
            </span>
          ))}
          {removedPerms.map((p) => (
            <span key={`rm-${p}`} className="pill mono">
              - {p}
            </span>
          ))}
        </div>
      )}
      {missingDigest ? (
        <div role="alert">{t('plugin.invalidDigest')}</div>
      ) : report.package_sha256 && (
        <code style={{ overflowWrap: 'anywhere', fontSize: 12 }}>
          {t('plugin.inspectionDigest')} {report.package_sha256}
        </code>
      )}
      {migration && validMigration && (
        <label>
          <input
            type="checkbox"
            checked={approvedMigration === migration}
            onChange={(event) => setApprovedMigration(event.target.checked ? migration : null)}
          />
          {moduleMigration ? <>
            {t('plugin.allowWorkspaceModule')} <code>ui:client_module</code> <code>{addedPerms.find(p => p.startsWith('ui:slot:'))}</code>
          </> : <>{t('plugin.allowSessionDocuments')} <code>event:request:host.session.document</code></>}
        </label>
      )}
      {incompatible && (
        <label>
          <input
            type="checkbox"
            checked={acceptCompatibility}
            onChange={(e) => setAcceptCompatibility(e.target.checked)}
          />
          {t('plugin.compatibilityRisk')} {report.compatibility.reason}
        </label>
      )}
      {needsTrust && (local ? (
        <label>
          <input
            type="checkbox"
            checked={acceptDevelopment}
            onChange={(e) => setAcceptDevelopment(e.target.checked)}
          />
          {t('plugin.developmentRisk')}
        </label>
      ) : (
        <div role="alert">
          {t('plugin.publisherRequired')}
        </div>
      ))}
      {(acceptCompatibility || acceptDevelopment) && (
        <input
          className="text-input"
          aria-label={t('plugin.exceptionReason')}
          placeholder={t('plugin.exceptionReason')}
          value={reason}
          onChange={(e) => setReason(e.target.value)}
        />
      )}
      <div style={{ display: 'flex', gap: 8 }}>
        <button type="button" className="btn primary" data-testid="plugin-confirm-install" disabled={blocked} onClick={() => void submit()}>
          {incompatible || needsTrust ? t('plugin.acceptRisk', { action: actionLabel }) : actionLabel}
        </button>
        {onCancel && (
          <button type="button" className="btn ghost" disabled={busy} onClick={onCancel}>
            {t('common.cancel')}
          </button>
        )}
      </div>
    </div>
  );
}
