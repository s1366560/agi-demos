import React, { useState } from 'react';
import { ShieldAlert, ShieldCheck } from 'lucide-react';

import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import type { PluginInstallRequestDto } from '@/generated/PluginInstallRequestDto';

export type InstallPlugin = (request: PluginInstallRequestDto) => Promise<void>;

function verified(report: PluginInspectDto): boolean {
  return report.trusted === true && Boolean(report.signer_key_id?.trim());
}

export function PluginPublisher({ report }: { report: PluginInspectDto }): React.JSX.Element {
  const trusted = verified(report);
  const key = report.signer_key_id?.trim();
  return (
    <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, alignItems: 'center' }}>
      <span className={trusted ? 'pill ok' : 'pill'}>
        {trusted ? <ShieldCheck size={13} /> : <ShieldAlert size={13} />}
        {trusted ? 'Trusted publisher' : key ? 'Untrusted publisher' : 'Unsigned package'}
      </span>
      {key && <code style={{ overflowWrap: 'anywhere' }}>{key}</code>}
    </div>
  );
}

export function PluginInstallReview({
  report,
  spec,
  profile,
  onInstall,
  onCancel,
}: {
  report: PluginInspectDto;
  spec: string;
  profile: string | undefined;
  onInstall: InstallPlugin;
  onCancel?: () => void;
}): React.JSX.Element {
  const incompatible = report.compatibility.state === 'incompatible';
  const needsTrust = report.requires_publisher_trust !== false && !verified(report);
  const missingDigest = report.requires_publisher_trust !== false &&
    !/^[a-f0-9]{64}$/.test(report.package_sha256 ?? '');
  const local = profile === 'desktop' || profile === 'headless';
  const [acceptCompatibility, setAcceptCompatibility] = useState(false);
  const [acceptDevelopment, setAcceptDevelopment] = useState(false);
  const [reason, setReason] = useState('');
  const [busy, setBusy] = useState(false);
  const blocked =
    busy ||
    missingDigest ||
    !report.entries_valid ||
    (incompatible && !acceptCompatibility) ||
    (needsTrust && (!local || !acceptDevelopment));

  async function submit() {
    if (blocked) return;
    setBusy(true);
    try {
      await onInstall({
        spec,
        allow_incompatible: acceptCompatibility,
        accept_risk: acceptCompatibility || acceptDevelopment,
        risk_reason: reason.trim() || null,
        ...(report.package_sha256 ? { expected_sha256: report.package_sha256 } : {}),
      });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      style={{ display: 'grid', gap: 10 }}
      data-testid={incompatible ? 'compat-risk-confirm' : undefined}
    >
      <PluginPublisher report={report} />
      {missingDigest ? (
        <div role="alert">Missing or invalid inspection digest. Inspect the package again.</div>
      ) : report.package_sha256 && (
        <code style={{ overflowWrap: 'anywhere', fontSize: 12 }}>
          Inspection SHA-256 {report.package_sha256}
        </code>
      )}
      {incompatible && (
        <label>
          <input
            type="checkbox"
            checked={acceptCompatibility}
            onChange={(e) => setAcceptCompatibility(e.target.checked)}
          />
          Accept compatibility risk and grant a profile exemption. {report.compatibility.reason}
        </label>
      )}
      {needsTrust && (local ? (
        <label>
          <input
            type="checkbox"
            checked={acceptDevelopment}
            onChange={(e) => setAcceptDevelopment(e.target.checked)}
          />
          Accept development risk for this installation. The publisher could not be verified.
        </label>
      ) : (
        <div role="alert">
          This profile requires a trusted publisher. Development exceptions are available only
          on desktop and headless hosts.
        </div>
      ))}
      {(acceptCompatibility || acceptDevelopment) && (
        <input
          className="text-input"
          aria-label="Reason for granting an exception"
          placeholder="Reason for granting an exception (optional)"
          value={reason}
          onChange={(e) => setReason(e.target.value)}
        />
      )}
      <div style={{ display: 'flex', gap: 8 }}>
        <button type="button" className="btn primary" disabled={blocked} onClick={() => void submit()}>
          {incompatible || needsTrust ? 'Accept Risk & Install' : 'Install'}
        </button>
        {onCancel && (
          <button type="button" className="btn ghost" disabled={busy} onClick={onCancel}>
            Cancel
          </button>
        )}
      </div>
    </div>
  );
}
