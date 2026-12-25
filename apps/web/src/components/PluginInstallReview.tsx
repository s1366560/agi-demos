import { declaresNotifications, NotificationGrant } from './NotificationGrant';
import React, { useId, useState } from 'react';
import { ShieldAlert, ShieldCheck } from 'lucide-react';

import { needsApproval, PluginUpdateChanges, validReview } from './PluginUpdateReview';
import { useI18n } from '@/i18n/localeRuntime';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';
import type { PluginInstallRequestDto } from '@/generated/PluginInstallRequestDto';
import type { PluginUpdateRequestDto } from '@/generated/PluginUpdateRequestDto';

export type InstallPlugin = (request: PluginInstallRequestDto) => Promise<void>;
export type UpdatePlugin = (pluginId: string, request?: PluginUpdateRequestDto) => Promise<void>;
export type ReviewMode = 'install' | 'update' | 'reinstall';

function verified(report: PluginInspectDto): boolean {
  return report.trusted === true && Boolean(report.signer_key_id?.trim());
}

function permissionMatchesGrant(granted: string, requested: string): boolean {
  if (granted === requested) return true;
  if (granted === 'ui:notify' || requested === 'ui:notify') return false;
  if (granted === '*') return true;
  return granted.endsWith('*') && requested.startsWith(granted.slice(0, -1));
}

const SEMVER_RE = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$/;

function isStrictDowngrade(target: string, current: string): boolean {
  const mt = SEMVER_RE.exec(target.trim());
  const mc = SEMVER_RE.exec(current.trim());
  if (!mt || !mc) return false;
  for (let i = 1; i <= 3; i += 1) {
    const a = Number(mt[i]);
    const b = Number(mc[i]);
    if (a !== b) return a < b;
  }
  const preT = mt[4];
  const preC = mc[4];
  if (!preT && !preC) return false;
  if (preT && !preC) return true;
  if (!preT && preC) return false;
  const idsT = preT!.split('.');
  const idsC = preC!.split('.');
  const len = Math.min(idsT.length, idsC.length);
  for (let i = 0; i < len; i += 1) {
    if (idsT[i] === idsC[i]) continue;
    const numT = /^\d+$/.test(idsT[i]);
    const numC = /^\d+$/.test(idsC[i]);
    if (numT && numC) return Number(idsT[i]) < Number(idsC[i]);
    if (numT !== numC) return numT;
    return idsT[i] < idsC[i];
  }
  return idsT.length < idsC.length;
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
  canManageGrants = false,
  installedPlugins,
  onInstall,
  onUpdate,
  onCancel,
}: {
  report: PluginInspectDto;
  spec: string;
  profile: string | undefined;
  mode?: ReviewMode;
  canManageGrants?: boolean;
  installedPlugins?: readonly InstalledPluginDto[];
  onInstall: InstallPlugin;
  onUpdate?: UpdatePlugin;
  onCancel?: () => void;
}): React.JSX.Element {
  const { t } = useI18n();
  const requiredPermsHeadingId = useId();
  const localMarket = spec.startsWith('local-market:');
  const incompatible = report.compatibility.state === 'incompatible';
  const hardBlocked =
    incompatible &&
    (report.compatibility.reason?.includes('ERR_CLIENT_UPGRADE_REQUIRED') ||
      report.compatibility.reason?.includes('ERR_UNSUPPORTED_ENVIRONMENT') ||
      false);
  const needsTrust = report.requires_publisher_trust !== false && !verified(report);
  const missingDigest = (localMarket || report.requires_publisher_trust !== false) &&
    !/^[a-f0-9]{64}$/.test(report.package_sha256 ?? '');
  const local = profile === 'desktop' || profile === 'headless';
  const [acceptCompatibility, setAcceptCompatibility] = useState(false);
  const [acceptDevelopment, setAcceptDevelopment] = useState(false);
  const [confirmedDowngradeKey, setConfirmedDowngradeKey] = useState<string | null>(null);
  const [approvedMigration, setApprovedMigration] = useState<string | null>(null);
  const review = mode !== 'install' && onUpdate ? report.update_review : undefined;
  const isDowngrade =
    mode !== 'install' &&
    report.installed &&
    Boolean(report.installed_version) &&
    isStrictDowngrade(report.version, report.installed_version!);
  const downgradeKey = `${report.id}:${report.installed_version ?? ''}->${report.version}:${report.package_sha256 ?? ''}`;
  const confirmDowngrade = confirmedDowngradeKey === downgradeKey;
  const [choice, setChoice] = useState<{key: string; allow: boolean}>();
  // A local reinstall or a custom package may not have an update review.
  // Show the prior choice only for this installed version. Leave an untouched
  // switch out of the request so only the host can retain prior consent.
  const retained = report.installed && (report.update_review?.notification_granted ??
    installedPlugins?.some(row => row.id === report.id && row.version === report.installed_version &&
      declaresNotifications(row) && row.permissions_granted.includes('ui:notify')) ?? false);
  const grantKey = JSON.stringify([report.id, report.package_sha256, report.update_review?.review_token, retained]);
  const allow = choice?.key === grantKey ? choice.allow : retained;
  const optional = declaresNotifications(report) && canManageGrants
    && /^[a-f0-9]{64}$/.test(report.package_sha256 ?? '');
  const decision = optional && choice?.key === grantKey ? { allow_notifications:allow } : {};
  const matchesReport = review && validReview(review) && report.installed && verified(report)
    && review.plugin_id === report.id && review.current_version === report.installed_version
    && review.target_version === report.version && review.signer_key_id === report.signer_key_id
    && review.expected_sha256 === report.package_sha256;
  const requiresConsent = review && matchesReport && needsApproval(review);
  const force = localMarket && mode === 'reinstall';
  // Even same-signer repairs of skipped packages need the inspected release.
  // Exceptions use the digest-bound update path and cannot override consent.
  const reviewed = matchesReport && !acceptCompatibility && !acceptDevelopment && !force && !isDowngrade;
  const [approvedReview, setApprovedReview] = useState<string | null>(null);
  const moduleMigration = report.ui_module_migration;
  const migration = review ? undefined : moduleMigration ?? report.session_document_migration;
  const validMigration = !(moduleMigration && report.session_document_migration) && report.installed && verified(report) &&
    /^[a-f0-9]{64}$/.test(report.package_sha256 ?? '') && /^[a-f0-9]{64}$/.test(migration ?? '');
  const [reason, setReason] = useState('');
  const [busy, setBusy] = useState(false);
  const addedPerms = report.added_permissions ?? [];
  const removedPerms = report.removed_permissions ?? [];
  const requiredPerms = report.permissions_required ?? [];
  const optionalPerms = report.permissions_optional ?? [];
  const installedRow = installedPlugins?.find((row) => row.id === report.id);
  const ungrantedDowngradePerms = isDowngrade && !review
    ? (installedRow
        ? report.permissions_required.filter(
            (req) => !installedRow.permissions_granted.some((g) => permissionMatchesGrant(g, req)),
          )
        : addedPerms)
    : [];
  const downgradeAddsPermissions = ungrantedDowngradePerms.length > 0;
  const blocked =
    busy ||
    missingDigest ||
    (review && !matchesReport) ||
    (requiresConsent && (!reviewed || incompatible || !canManageGrants || approvedReview !== review.review_token)) ||
    (migration !== undefined && (!canManageGrants || !validMigration || approvedMigration !== migration)) ||
    !report.entries_valid ||
    hardBlocked ||
    downgradeAddsPermissions ||
    (isDowngrade && !confirmDowngrade) ||
    (incompatible && !acceptCompatibility) ||
    (needsTrust && (!local || !acceptDevelopment));

  async function submit() {
    if (blocked) return;
    setBusy(true);
    try {
      const approval = migration && approvedMigration === migration
        ? moduleMigration ? { ui_module_migration: migration } : { session_document_migration: migration }
        : {};
      if (mode !== 'install' && onUpdate) {
        await onUpdate(report.id, {
          ...(reviewed ? { approved_review: review } : approval),
          ...decision,
          target_version: report.version,
          ...(localMarket ? { local_spec: spec } : {}),
          allow_incompatible: acceptCompatibility,
          accept_risk: acceptCompatibility || acceptDevelopment,
          risk_reason: reason.trim() || undefined,
          allow_downgrade: isDowngrade && confirmDowngrade,
          force,
          ...(report.package_sha256 ? { expected_sha256: report.package_sha256 } : {}),
        });
      } else {
        await onInstall({
          ...approval,
          ...decision,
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
  const otherAdded = requiresConsent ? addedPerms.filter(p => !review.missing_permissions.includes(p)) : addedPerms;

  return (
    <div
      style={{ display: 'grid', gap: 10 }}
      data-testid={incompatible ? 'compat-risk-confirm' : undefined}
    >
      <PluginPublisher report={report} />
      {!report.entries_valid && (
        <div role="alert" data-testid="plugin-entry-invalid-alert">
          {t('plugin.entryInvalid')}
        </div>
      )}
      {!report.installed && (
        <div
          style={{ display: 'grid', gap: 6, fontSize: 12 }}
          data-testid="install-permissions-summary"
        >
          {requiredPerms.length === 0 && optionalPerms.length === 0 ? (
            <span style={{ color: 'var(--text-muted)' }}>{t('plugin.install.noPermissions')}</span>
          ) : (
            <>
              {requiredPerms.length > 0 && (
                <div style={{ display: 'grid', gap: 4 }}>
                  <strong id={requiredPermsHeadingId}>
                    {t('plugin.install.requiredPermissions', { count: requiredPerms.length })}
                  </strong>
                  <div
                    role="region"
                    aria-labelledby={requiredPermsHeadingId}
                    tabIndex={0}
                    style={{ maxHeight: 160, overflowY: 'auto' }}
                  >
                    <ul
                      role="list"
                      style={{
                        display: 'flex',
                        flexWrap: 'wrap',
                        gap: 6,
                        listStyle: 'none',
                        margin: 0,
                        padding: 0,
                      }}
                    >
                      {requiredPerms.map((p) => (
                        <li key={`req-${p}`}>
                          <code
                            className="pill mono"
                            style={{ whiteSpace: 'normal', overflowWrap: 'anywhere' }}
                          >
                            {p}
                          </code>
                        </li>
                      ))}
                    </ul>
                  </div>
                </div>
              )}
              {optionalPerms.length > 0 && (
                <div style={{ display: 'grid', gap: 4 }}>
                  <strong>{t('plugin.install.optionalPermissions', { count: optionalPerms.length })}</strong>
                  <ul
                    role="list"
                    style={{
                      display: 'flex',
                      flexWrap: 'wrap',
                      gap: 6,
                      listStyle: 'none',
                      margin: 0,
                      padding: 0,
                    }}
                  >
                    {optionalPerms.map((p) => (
                      <li key={`opt-${p}`}>
                        <code
                          className="pill mono"
                          style={{ whiteSpace: 'normal', overflowWrap: 'anywhere' }}
                        >
                          {p}
                        </code>
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </>
          )}
        </div>
      )}
      {optional && <NotificationGrant checked={allow} disabled={busy}
        onChange={value => setChoice({ key:grantKey, allow:value })} />}
      {report.installed && report.installed_version && (
        <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
          {t('plugin.versionChange')} <code className="mono">v{report.installed_version}</code> -&gt;{' '}
          <code className="mono">v{report.version}</code>
        </div>
      )}
      {(otherAdded.length > 0 || removedPerms.length > 0) && (
        <div
          style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}
          data-testid="permission-diff-summary"
        >
          {otherAdded.map((p) => (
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
      {review && !matchesReport && <div role="alert">{t('plugin.update.stale')}</div>}
      {review && requiresConsent && (
        <>
          <PluginUpdateChanges review={review} />
          {incompatible ? <div role="alert">{t('plugin.update.incompatible')}</div> : canManageGrants ? (
            <label>
              <input type="checkbox" data-testid="plugin-update-consent"
                checked={approvedReview === review.review_token}
                onChange={event => setApprovedReview(event.target.checked ? review.review_token : null)} />
              {t('plugin.update.consent')}
            </label>
          ) : <div role="alert">{t('plugin.update.noGrantAccess')}</div>}
        </>
      )}
      {migration && validMigration && !canManageGrants && <div role="alert">{t('plugin.update.noGrantAccess')}</div>}
      {migration && validMigration && canManageGrants && (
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
      {downgradeAddsPermissions ? (
        <div role="alert" data-testid="downgrade-perms-blocked">
          {t('plugin.downgrade.addedPermissionsBlocked')}
        </div>
      ) : isDowngrade && !hardBlocked && (
        <label>
          <input
            type="checkbox"
            data-testid="plugin-downgrade-confirm"
            checked={confirmDowngrade}
            onChange={(e) => setConfirmedDowngradeKey(e.target.checked ? downgradeKey : null)}
          />
          {t('plugin.downgrade.confirm', {
            current: report.installed_version ?? '',
            target: report.version,
          })}
        </label>
      )}
      {hardBlocked ? (
        <div role="alert" data-testid="compat-hard-blocked">
          {t('plugin.hardBlockedReason')} {report.compatibility.reason}
        </div>
      ) : incompatible && !requiresConsent && (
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
