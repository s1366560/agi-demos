import { declaresNotifications, NotificationGrant } from './NotificationGrant';
import React, { useState } from 'react';
import { CheckCircle2, Download, Layers, Loader2 } from 'lucide-react';

import { pluginKindLabel } from './pluginLabels';
import { catalogDefault } from '@/i18n/dictionaries/pluginMarket';
import { useI18n } from '@/i18n/localeRuntime';
import type { InstallPlanDto } from '@/generated/InstallPlanDto';
import type { MarketPackSummaryDto } from '@/generated/MarketPackSummaryDto';

export interface PluginMarketPacksProps {
  canManageGrants?: boolean;
  packs: MarketPackSummaryDto[];
  onPlanInstall: (specs: string[]) => Promise<InstallPlanDto | null>;
  onBatchInstall: (specs: string[], planSha256: string, grants?: string[]) => Promise<void>;
}

export function PluginMarketPacks({
  packs, canManageGrants,
  onPlanInstall,
  onBatchInstall,
}: PluginMarketPacksProps): React.JSX.Element | null {
  const { t } = useI18n();
  const packName = (pack: MarketPackSummaryDto) => catalogDefault(t, `pack.${pack.id}.name`, pack.name);
  const [busyPackId, setBusyPackId] = useState<string | null>(null);
  const [grants, setGrants] = useState<string[]>([]);
  const [preview, setPreviewPack] = useState<{
    pack: MarketPackSummaryDto;
    plan: InstallPlanDto;
  } | null>(null);

  if (packs.length === 0) return null;
  const previewPack = preview && packs.some(pack => pack.id === preview.pack.id &&
    pack.installed_count === preview.pack.installed_count && pack.total_count === preview.pack.total_count)
    ? preview : null;
  const plan = previewPack?.plan;
  const incomplete = !plan?.plan_sha256 || !plan.steps.length || plan.unresolved.length > 0;
  const blocked = busyPackId !== null || incomplete || !plan?.to_install_count;

  const handlePreview = async (pack: MarketPackSummaryDto): Promise<void> => {
    if (busyPackId !== null) return;
    setPreviewPack(null);
    setGrants([]);
    setBusyPackId(pack.id);
    try {
      const plan = await onPlanInstall([`pack:${pack.id}`]);
      if (plan) {
        setPreviewPack({ pack, plan });
      }
    } finally {
      setBusyPackId(null);
    }
  };

  const handleConfirmInstall = async (): Promise<void> => {
    if (!previewPack || blocked) return;
    const targetId = previewPack.pack.id;
    setBusyPackId(targetId);
    try {
      const specs = ['pack:' + targetId];
      if (canManageGrants && grants.length) await onBatchInstall(specs, previewPack.plan.plan_sha256, grants);
      else await onBatchInstall(specs, previewPack.plan.plan_sha256);
      setPreviewPack(null);
    } finally {
      setBusyPackId(null);
    }
  };

  return (
    <div data-testid="market-starter-packs">
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: 8,
          marginBottom: 8,
          fontSize: 13,
          fontWeight: 600,
        }}
      >
        <Layers size={15} />
        <span>{t('plugin.packHeading')}</span>
      </div>

      <div
        style={{
          display: 'grid',
          gridTemplateColumns: 'repeat(auto-fit, minmax(min(232px, 100%), 1fr))',
          gap: 12,
        }}
      >
        {packs.map((pack) => {
          const complete = pack.installed_count >= pack.total_count && pack.total_count > 0;
          const busy = busyPackId === pack.id;
          return (
            <div
              key={pack.id}
              data-testid={`market-pack-${pack.id}`}
              className="card"
              style={{
                display: 'flex',
                flexDirection: 'column',
                justifyContent: 'space-between',
                gap: 8,
                padding: 12,
              }}
            >
              <div>
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: 6,
                    marginBottom: 4,
                  }}
                >
                  <strong style={{ fontSize: 13 }}>{packName(pack)}</strong>
                  <span className="badge" style={{ fontSize: 11 }}>
                    {pack.installed_count}/{pack.total_count}
                  </span>
                </div>
                <p style={{ fontSize: 12, opacity: 0.78, margin: 0 }}>
                  {catalogDefault(t, `pack.${pack.id}.description`, pack.description)}
                </p>
              </div>

              <div style={{ display: 'flex', justifyContent: 'flex-end' }}>
                {complete ? (
                  <span
                    className="badge"
                    style={{ display: 'inline-flex', alignItems: 'center', gap: 4, fontSize: 11 }}
                  >
                    <CheckCircle2 size={12} />
                    <span>{t('plugin.installed')}</span>
                  </span>
                ) : (
                  <button
                    type="button"
                    className="btn sm primary"
                    disabled={busyPackId !== null}
                    onClick={() => void handlePreview(pack)}
                  >
                    {busy ? <Loader2 size={12} className="spin" /> : <Download size={12} />}
                    <span>{t('plugin.packInstall')}</span>
                  </button>
                )}
              </div>
            </div>
          );
        })}
      </div>

      {previewPack && (
        <div
          className="card"
          data-testid="pack-install-plan-preview"
          style={{ marginTop: 10, borderColor: 'var(--accent)' }}
        >
          <div style={{ fontWeight: 600, marginBottom: 6 }}>
            {t('plugin.packReview', { name: packName(previewPack.pack), count: previewPack.plan.to_install_count })}
          </div>
          {incomplete && <div role="alert" style={{ overflowWrap: 'anywhere' }}>
            {previewPack.plan.unresolved.length
              ? t('plugin.packUnresolved', { ids: previewPack.plan.unresolved.join(', ') })
              : t('plugin.packIncomplete')}
          </div>}
          <ol style={{ paddingLeft: 20, marginBottom: 10, overflowWrap: 'anywhere' }}>
            {previewPack.plan.steps.map(step => (
              <li key={step.plugin_id}>
                <code>{step.plugin_id}@{step.version}</code> · {pluginKindLabel(t, step.runtime_kind)}
                {step.already_installed && <span className="badge">{t('plugin.installed')}</span>}
                {!step.official && !step.already_installed && <span className="badge">{t('plugin.packOther')}</span>}
                {step.required_by.length > 0 && <div>{t('plugin.packRequired', { ids: step.required_by.join(', ') })}</div>}
                {canManageGrants && !step.already_installed && declaresNotifications(step) &&
                  <NotificationGrant checked={grants.includes(step.plugin_id)} disabled={!!busyPackId}
                    onChange={checked => setGrants(prev => checked ? [...prev, step.plugin_id] :
                      prev.filter(id => id !== step.plugin_id))} />}
                {step.permissions.length > 0 && <div>{t('plugin.packPermissions', { ids: step.permissions.join(', ') })}</div>}
              </li>
            ))}
          </ol>
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
            <button
              type="button"
              className="btn sm primary"
              disabled={blocked}
              onClick={() => void handleConfirmInstall()}
            >
              {t('plugin.packConfirm', { count: previewPack.plan.to_install_count })}
            </button>
            <button
              type="button"
              className="btn sm ghost"
              disabled={busyPackId !== null}
              onClick={() => setPreviewPack(null)}
            >
              {t('common.cancel')}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
