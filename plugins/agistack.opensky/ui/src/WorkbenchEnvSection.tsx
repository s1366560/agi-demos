import type React from 'react';
import { ExternalLink, FolderOpen, Lock, Monitor, Shield, Unlock, Video } from 'lucide-react';
import type { PrincipalDto } from '@agistack/plugin-contracts';
import type { OpenskyDisplayDto } from '@agistack/opensky-contracts/generated/OpenskyDisplayDto';
import type { OpenskyRecordingDto } from '@agistack/opensky-contracts/generated/OpenskyRecordingDto';

import type { OpenskyI18nKey } from './locale';
import type {
  DesktopPermissionTarget,
  PermissionsSnapshotResponse,
  WindowLockResponse,
} from './openskyApi';

const PERM_TARGETS: readonly DesktopPermissionTarget[] = [
  'accessibility',
  'screen',
  'microphone',
];

/** Returns true when principal is absent (local/unrestricted) or holds manage capability. */
export function canManageOpensky(principal: PrincipalDto | null | undefined): boolean {
  if (!principal) return true;
  const role = principal.role?.trim().toLowerCase();
  if (role === 'owner' || role === 'admin') return true;
  const perms = Array.isArray(principal.permissions) ? principal.permissions : [];
  return perms.includes('*') || perms.includes('agistack.opensky:manage');
}

/** Resolves an OS permission status preferring `bridge_permissions` and normalizing booleans. */
export function resolvePermissionStatus(
  snapshot: PermissionsSnapshotResponse | null,
  target: DesktopPermissionTarget,
): string {
  const bridgeVal = snapshot?.bridge_permissions?.[target];
  const driverVal = snapshot?.permissions?.[target];
  const raw = bridgeVal !== undefined && bridgeVal !== null ? bridgeVal : driverVal;
  if (raw === true) return 'granted';
  if (raw === false) return 'denied';
  if (typeof raw === 'string' && raw.trim()) {
    const normalized = raw.trim().toLowerCase();
    return normalized === 'not_determined' ? 'not-determined' : normalized;
  }
  return 'unknown';
}

function recordingBasename(outputPath: string): string {
  const parts = outputPath.split(/[\\/]/);
  return parts[parts.length - 1] || outputPath;
}

export interface WorkbenchEnvSectionProps {
  tr: (key: OpenskyI18nKey, params?: Record<string, string | number>) => string;
  canManage: boolean;
  busy: string | null;
  recordingActive: boolean;
  recordingSeconds: number;
  displays: OpenskyDisplayDto[];
  windowLock: WindowLockResponse | null;
  recordings: OpenskyRecordingDto[];
  permissions: PermissionsSnapshotResponse | null;
  onToggleWindowLock: () => Promise<void>;
  onSelectDisplay: (displayId: string) => Promise<void>;
  onRecordingSecondsChange: (seconds: number) => void;
  onToggleRecording: () => Promise<void>;
  onRevealRecording: (rec: OpenskyRecordingDto) => Promise<void>;
  onPermissionAction: (target: DesktopPermissionTarget, openOs: boolean) => Promise<void>;
}

export function WorkbenchEnvSection({
  tr,
  canManage,
  busy,
  recordingActive,
  recordingSeconds,
  displays,
  windowLock,
  recordings,
  permissions,
  onToggleWindowLock,
  onSelectDisplay,
  onRecordingSecondsChange,
  onToggleRecording,
  onRevealRecording,
  onPermissionAction,
}: WorkbenchEnvSectionProps): React.JSX.Element {
  const clampedSeconds = Math.max(1, Math.min(15, Math.round(recordingSeconds || 5)));

  return (
    <>
      <section className="opensky-card" data-testid="opensky-displays-section">
        <div className="opensky-card-header">
          <div className="opensky-inline-title">
            <Monitor size={15} />
            <h3>{tr('opensky.workbench.displays')}</h3>
          </div>
          <button
            type="button"
            className="btn sm"
            disabled={busy !== null}
            onClick={() => void onToggleWindowLock()}
          >
            {windowLock?.window_locked ? <Unlock size={12} /> : <Lock size={12} />}
            {windowLock?.window_locked
              ? tr('opensky.live.releaseLock')
              : tr('opensky.live.lockWindow')}
          </button>
        </div>
        <ul className="opensky-list">
          {displays.map((disp) => (
            <li key={disp.id} className="opensky-list-row">
              <div className="opensky-row-title">
                <strong>{disp.name}</strong>
                <span className="mono opensky-muted">
                  {disp.width}x{disp.height} @{disp.scale_factor}x
                </span>
                {disp.is_primary && (
                  <span className="pill">{tr('opensky.workbench.primary')}</span>
                )}
                {disp.is_selected && (
                  <span className="pill ok">{tr('opensky.workbench.selected')}</span>
                )}
              </div>
              {!disp.is_selected && (
                <button
                  type="button"
                  className="btn sm"
                  data-testid={`opensky-select-display-${disp.id}`}
                  disabled={!canManage || busy !== null}
                  onClick={() => void onSelectDisplay(disp.id)}
                >
                  {tr('opensky.workbench.selectDisplay')}
                </button>
              )}
            </li>
          ))}
        </ul>
      </section>

      <section className="opensky-card" data-testid="opensky-env-section">
        <div className="opensky-card-header">
          <div className="opensky-inline-title">
            <Video size={15} />
            <h3>{tr('opensky.workbench.recordings')}</h3>
          </div>
          <div className="opensky-row-actions">
            <label className="opensky-inline-title">
              <span className="opensky-muted">{tr('opensky.workbench.recordingDuration')}</span>
              <input
                type="number"
                className="text-input"
                min={1}
                max={15}
                step={1}
                data-testid="opensky-recording-duration"
                disabled={busy !== null || recordingActive}
                value={clampedSeconds}
                onChange={(e) => {
                  const next = Number.parseInt(e.target.value, 10);
                  if (Number.isFinite(next)) {
                    onRecordingSecondsChange(Math.max(1, Math.min(15, next)));
                  }
                }}
              />
            </label>
            <button
              type="button"
              className="btn sm"
              data-testid="opensky-recording-toggle"
              disabled={busy !== null}
              onClick={() => void onToggleRecording()}
            >
              {recordingActive
                ? tr('opensky.workbench.stopRecording')
                : tr('opensky.workbench.startRecording', { seconds: clampedSeconds })}
            </button>
          </div>
        </div>
        {recordings.length === 0 ? (
          <p className="opensky-muted" data-testid="opensky-recordings-empty">
            {tr('opensky.workbench.noRecordings')}
          </p>
        ) : (
          <ul className="opensky-list" data-testid="opensky-recordings-list">
            {recordings.map((rec) => (
              <li
                key={rec.id}
                className="opensky-list-row"
                data-testid={`opensky-recording-${rec.id}`}
              >
                <div className="opensky-list-main">
                  <div className="opensky-row-title">
                    <span className="mono">{rec.id}</span>
                    <span className={rec.status === 'completed' ? 'pill ok' : 'pill'}>
                      {rec.status}
                    </span>
                    <span className="mono opensky-muted">{rec.duration_seconds}s</span>
                  </div>
                  {rec.output_path && (
                    <span
                      className="mono opensky-muted"
                      title={rec.output_path}
                      data-testid={`opensky-recording-path-${rec.id}`}
                    >
                      {recordingBasename(rec.output_path)}
                    </span>
                  )}
                </div>
                <div className="opensky-row-actions">
                  <button
                    type="button"
                    className="btn sm"
                    data-testid={`opensky-reveal-recording-${rec.id}`}
                    disabled={!rec.output_path || busy !== null}
                    onClick={() => void onRevealRecording(rec)}
                  >
                    <FolderOpen size={12} />
                    {tr('opensky.workbench.revealRecording')}
                  </button>
                </div>
              </li>
            ))}
          </ul>
        )}

        <div className="opensky-card-header opensky-subsection-header">
          <div className="opensky-inline-title">
            <Shield size={15} />
            <h3>{tr('opensky.workbench.permissions')}</h3>
            {permissions?.platform && <span className="pill mono">{permissions.platform}</span>}
          </div>
        </div>
        {permissions?.surface_bridge_connected === false && (
          <div
            className="opensky-error"
            role="status"
            data-testid="opensky-bridge-disconnected-notice"
          >
            {tr('opensky.workbench.bridgeDisconnected')}
          </div>
        )}
        <ul className="opensky-list">
          {PERM_TARGETS.map((target) => {
            const permText = resolvePermissionStatus(permissions, target);
            const pillClass =
              permText === 'granted'
                ? 'pill ok'
                : permText === 'denied' || permText === 'restricted'
                  ? 'pill err'
                  : 'pill';
            return (
              <li key={target} className="opensky-list-row">
                <div className="opensky-row-title">
                  <strong className="mono">{target}</strong>
                  <span className={pillClass} data-testid={`opensky-perm-status-${target}`}>
                    {permText}
                  </span>
                </div>
                <div className="opensky-row-actions">
                  <button
                    type="button"
                    className="btn sm"
                    data-testid={`opensky-perm-request-${target}`}
                    disabled={
                      !canManage ||
                      busy !== null ||
                      permissions?.surface_bridge_connected === false
                    }
                    onClick={() => void onPermissionAction(target, false)}
                  >
                    {tr('opensky.workbench.requestPerm')}
                  </button>
                  <button
                    type="button"
                    className="btn ghost sm"
                    data-testid={`opensky-perm-settings-${target}`}
                    disabled={!canManage || busy !== null}
                    onClick={() => void onPermissionAction(target, true)}
                  >
                    <ExternalLink size={12} />
                    {tr('opensky.workbench.openOsSettings')}
                  </button>
                </div>
              </li>
            );
          })}
        </ul>
      </section>
    </>
  );
}
