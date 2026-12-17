import React, { useState } from 'react';
import { CheckCircle2, Download, Layers, Loader2 } from 'lucide-react';

import type { InstallPlanDto } from '@/generated/InstallPlanDto';
import type { MarketPackSummaryDto } from '@/generated/MarketPackSummaryDto';

export interface PluginMarketPacksProps {
  packs: MarketPackSummaryDto[];
  onPlanInstall: (specs: string[]) => Promise<InstallPlanDto | null>;
  onBatchInstall: (specs: string[]) => Promise<void>;
}

export function PluginMarketPacks({
  packs,
  onPlanInstall,
  onBatchInstall,
}: PluginMarketPacksProps): React.JSX.Element | null {
  const [busyPackId, setBusyPackId] = useState<string | null>(null);
  const [previewPack, setPreviewPack] = useState<{
    pack: MarketPackSummaryDto;
    plan: InstallPlanDto;
  } | null>(null);

  if (packs.length === 0) return null;

  const handlePreview = async (pack: MarketPackSummaryDto): Promise<void> => {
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
    if (!previewPack) return;
    const targetId = previewPack.pack.id;
    setBusyPackId(targetId);
    try {
      await onBatchInstall([`pack:${targetId}`]);
      setPreviewPack(null);
    } finally {
      setBusyPackId(null);
    }
  };

  return (
    <div style={{ marginBottom: 16 }} data-testid="market-starter-packs">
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
        <span>Official Starter Packs</span>
      </div>

      <div
        style={{
          display: 'grid',
          gridTemplateColumns: 'repeat(auto-fill, minmax(240px, 1fr))',
          gap: 10,
        }}
      >
        {packs.map((pack) => {
          const complete = pack.installed_count >= pack.total_count && pack.total_count > 0;
          const busy = busyPackId === pack.id;
          return (
            <div
              key={pack.id}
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
                  <strong style={{ fontSize: 13 }}>{pack.name}</strong>
                  <span className="badge" style={{ fontSize: 11 }}>
                    {pack.installed_count}/{pack.total_count}
                  </span>
                </div>
                <p style={{ fontSize: 12, opacity: 0.78, margin: 0 }}>{pack.description}</p>
              </div>

              <div style={{ display: 'flex', justifyContent: 'flex-end' }}>
                {complete ? (
                  <span
                    className="badge"
                    style={{ display: 'inline-flex', alignItems: 'center', gap: 4, fontSize: 11 }}
                  >
                    <CheckCircle2 size={12} />
                    <span>Installed</span>
                  </span>
                ) : (
                  <button
                    type="button"
                    className="btn sm primary"
                    disabled={busy}
                    onClick={() => void handlePreview(pack)}
                  >
                    {busy ? <Loader2 size={12} className="spin" /> : <Download size={12} />}
                    <span>Install Pack</span>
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
            Install Plan: {previewPack.pack.name} ({previewPack.plan.to_install_count} to install)
          </div>
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginBottom: 10 }}>
            {previewPack.plan.steps.map((step) => (
              <span key={step.plugin_id} className="badge" style={{ fontSize: 11 }}>
                {step.plugin_id}@{step.version}
                {step.already_installed ? ' (installed)' : ''}
                {step.required_by.length > 0 ? ` (dep)` : ''}
              </span>
            ))}
          </div>
          <div style={{ display: 'flex', gap: 8 }}>
            <button
              type="button"
              className="btn sm primary"
              disabled={busyPackId !== null || previewPack.plan.to_install_count === 0}
              onClick={() => void handleConfirmInstall()}
            >
              Confirm & Install ({previewPack.plan.to_install_count})
            </button>
            <button
              type="button"
              className="btn sm ghost"
              onClick={() => setPreviewPack(null)}
            >
              Cancel
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
