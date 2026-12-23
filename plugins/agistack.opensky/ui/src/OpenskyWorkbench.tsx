import type React from 'react';
import { useCallback, useEffect, useRef, useState } from 'react';
import {
  Activity,
  AlertTriangle,
  CheckCircle2,
  OctagonAlert,
  Play,
  Plus,
  RefreshCw,
  Sparkles,
  Trash2,
} from 'lucide-react';
import { useI18n, usePluginScope, type ClientPluginViewProps } from '@agistack/plugin-ui-sdk';
import type { OpenskyDiagnosticsDto } from '@agistack/opensky-contracts/generated/OpenskyDiagnosticsDto';
import type { OpenskyDisplayDto } from '@agistack/opensky-contracts/generated/OpenskyDisplayDto';
import type { OpenskyLessonDto } from '@agistack/opensky-contracts/generated/OpenskyLessonDto';
import type { OpenskyRecordingDto } from '@agistack/opensky-contracts/generated/OpenskyRecordingDto';
import type { OpenskyStatusDto } from '@agistack/opensky-contracts/generated/OpenskyStatusDto';
import type { OpenskyWorkflowDto } from '@agistack/opensky-contracts/generated/OpenskyWorkflowDto';

import { translateOpensky, type OpenskyI18nKey } from './locale';
import {
  cancelLearning,
  controlRecording,
  createWorkflow,
  deleteWorkflow,
  fetchDiagnostics,
  fetchDisplays,
  fetchPermissions,
  fetchRecordings,
  fetchStatus,
  fetchWindowLock,
  fetchWorkflows,
  getDesktopRevealBridge,
  openPermissionSettings,
  requestPermission,
  reviewLearning,
  runWorkflow,
  saveLearning,
  selectDisplay,
  setWindowLock,
  startLearning,
  submitCommand,
  triggerEmergencyStop,
  type DesktopPermissionTarget,
  type PermissionsSnapshotResponse,
  type WindowLockResponse,
} from './openskyApi';
import { canManageOpensky, WorkbenchEnvSection } from './WorkbenchEnvSection';

function formatRejectReason(reason: unknown): string {
  return reason instanceof Error ? reason.message : String(reason);
}

export function OpenskyWorkbench({
  sdk,
}: Partial<ClientPluginViewProps> & Pick<ClientPluginViewProps, 'sdk'>): React.JSX.Element {
  const { locale: scopeLocale } = usePluginScope(sdk);
  const { t, locale: i18nLocale } = useI18n();
  const activeLocale = scopeLocale || i18nLocale || 'en';
  const tr = useCallback(
    (key: OpenskyI18nKey, params?: Record<string, string | number>) =>
      translateOpensky(key, activeLocale, t, params),
    [activeLocale, t],
  );
  const canManage = canManageOpensky(sdk.auth?.getPrincipal?.());

  const [status, setStatus] = useState<OpenskyStatusDto | null>(null);
  const [workflows, setWorkflows] = useState<OpenskyWorkflowDto[]>([]);
  const [diagnostics, setDiagnostics] = useState<OpenskyDiagnosticsDto | null>(null);
  const [displays, setDisplays] = useState<OpenskyDisplayDto[]>([]);
  const [windowLock, setWindowLockState] = useState<WindowLockResponse | null>(null);
  const [recordings, setRecordings] = useState<OpenskyRecordingDto[]>([]);
  const [permissions, setPermissions] = useState<PermissionsSnapshotResponse | null>(null);
  const [lesson, setLesson] = useState<OpenskyLessonDto | null>(null);

  const [varValues, setVarValues] = useState<Record<string, Record<string, string>>>({});
  const [showCreateForm, setShowCreateForm] = useState(false);
  const [wfName, setWfName] = useState('');
  const [wfDesc, setWfDesc] = useState('');
  const [wfLines, setWfLines] = useState('');
  const [lessonName, setLessonName] = useState('');
  const [recordingSeconds, setRecordingSeconds] = useState(5);

  const [busy, setBusy] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const refreshGenRef = useRef(0);

  const refreshAll = useCallback(async () => {
    const gen = ++refreshGenRef.current;
    const isLatest = (): boolean => gen === refreshGenRef.current;
    setBusy('refresh');
    setError(null);
    const results = await Promise.allSettled([
      fetchStatus(sdk).then((v) => { if (isLatest()) setStatus(v); }),
      fetchWorkflows(sdk).then((v) => { if (isLatest()) setWorkflows(v); }),
      fetchDiagnostics(sdk).then((v) => { if (isLatest()) setDiagnostics(v); }),
      fetchDisplays(sdk).then((v) => { if (isLatest()) setDisplays(v); }),
      fetchWindowLock(sdk).then((v) => { if (isLatest()) setWindowLockState(v); }),
      fetchRecordings(sdk).then((v) => { if (isLatest()) setRecordings(v); }),
      fetchPermissions(sdk).then((v) => { if (isLatest()) setPermissions(v); }),
    ]);
    if (!isLatest()) return;
    const statusResult = results[0];
    const rejected = results.filter(
      (r): r is PromiseRejectedResult => r.status === 'rejected',
    );
    if (statusResult.status === 'rejected') {
      setError(`Failed to load Opensky status: ${formatRejectReason(statusResult.reason)}`);
    } else if (rejected.length === results.length) {
      setError(`Failed to load Opensky workbench: ${formatRejectReason(rejected[0].reason)}`);
    } else if (rejected.length > 0) {
      setError(
        `Some Opensky sections could not be loaded (${rejected.length}/${results.length}): ${formatRejectReason(rejected[0].reason)}`,
      );
    }
    setBusy(null);
  }, [sdk]);

  useEffect(() => {
    void refreshAll();
    return () => {
      refreshGenRef.current += 1;
    };
  }, [refreshAll]);

  const handleRunDiagnostics = async (): Promise<void> => {
    setBusy('diagnostics');
    setError(null);
    try {
      const next = await fetchDiagnostics(sdk);
      setDiagnostics(next);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleRunWorkflow = async (wf: OpenskyWorkflowDto): Promise<void> => {
    setBusy(`run:${wf.id}`);
    setError(null);
    setNotice(null);
    try {
      const variables = varValues[wf.id] ?? {};
      const result = await runWorkflow(sdk, wf.id, {
        variables,
        display_id: status?.selected_display_id ?? null,
        window_only: null,
      });
      setNotice(
        `${wf.name}: ${result.status} (${result.steps_executed} steps, run ${result.run_id})`,
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleCreateWorkflow = async (e: React.FormEvent<HTMLFormElement>): Promise<void> => {
    e.preventDefault();
    if (!canManage) return;
    const lines = wfLines
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean);
    if (!wfName.trim() || lines.length === 0) return;
    setBusy('create-wf');
    setError(null);
    try {
      const created = await createWorkflow(sdk, {
        name: wfName.trim(),
        description: wfDesc.trim(),
        lines,
      });
      setWorkflows((prev) => [...prev, created]);
      setWfName('');
      setWfDesc('');
      setWfLines('');
      setShowCreateForm(false);
      setNotice(`Saved workflow "${created.name}".`);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleDeleteWorkflow = async (id: string): Promise<void> => {
    if (!canManage) return;
    setBusy(`del:${id}`);
    setError(null);
    try {
      await deleteWorkflow(sdk, id);
      setWorkflows((prev) => prev.filter((item) => item.id !== id));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleStartLearning = async (): Promise<void> => {
    if (!canManage || !lessonName.trim()) return;
    setBusy('learn-start');
    setError(null);
    try {
      const dto = await startLearning(sdk, lessonName.trim());
      setLesson(dto);
      setNotice(`Learning started: ${dto.name ?? lessonName.trim()}`);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleReviewLearning = async (): Promise<void> => {
    setBusy('learn-review');
    setError(null);
    try {
      const dto = await reviewLearning(sdk);
      setLesson(dto);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleSaveLearning = async (): Promise<void> => {
    if (!canManage) return;
    setBusy('learn-save');
    setError(null);
    try {
      const wf = await saveLearning(sdk, { name: lesson?.name ?? undefined });
      setWorkflows((prev) => [...prev, wf]);
      setLesson(null);
      setLessonName('');
      setNotice(`Saved learned workflow "${wf.name}".`);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleCancelLearning = async (): Promise<void> => {
    setBusy('learn-cancel');
    try {
      await cancelLearning(sdk);
      setLesson(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleSelectDisplay = async (displayId: string): Promise<void> => {
    if (!canManage) return;
    setBusy(`disp:${displayId}`);
    setError(null);
    try {
      await selectDisplay(sdk, displayId);
      setDisplays((prev) =>
        prev.map((d) => ({ ...d, is_selected: d.id === displayId })),
      );
      setStatus((prev) => (prev ? { ...prev, selected_display_id: displayId } : prev));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleToggleWindowLock = async (): Promise<void> => {
    setBusy('window-lock');
    setError(null);
    try {
      const next = await setWindowLock(
        sdk,
        windowLock?.window_locked ? { release: true } : { lock: true },
      );
      setWindowLockState(next);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleRecordingToggle = async (): Promise<void> => {
    setBusy('recording');
    setError(null);
    try {
      const clampedSecs = Math.max(1, Math.min(15, Math.round(recordingSeconds || 5)));
      if (status?.recording_active) {
        await controlRecording(sdk, { action: 'stop' });
      } else {
        await controlRecording(sdk, {
          action: 'start',
          duration_seconds: clampedSecs,
          display_id: status?.selected_display_id ?? null,
        });
      }
      const [nextStatus, nextRecs] = await Promise.all([
        fetchStatus(sdk),
        fetchRecordings(sdk),
      ]);
      setStatus(nextStatus);
      setRecordings(nextRecs);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleRevealRecording = async (rec: OpenskyRecordingDto): Promise<void> => {
    const targetPath = rec.output_path?.trim();
    if (!targetPath) return;
    setBusy(`reveal:${rec.id}`);
    setError(null);
    setNotice(null);
    try {
      const desktop = getDesktopRevealBridge();
      if (typeof desktop?.revealPath === 'function') {
        const revealed = await desktop.revealPath(targetPath);
        if (revealed) {
          setNotice(tr('opensky.workbench.recordingRevealed', { path: targetPath }));
        } else {
          setError(tr('opensky.workbench.recordingRevealUnavailable'));
        }
      } else {
        await navigator.clipboard?.writeText?.(targetPath).catch(() => undefined);
        setNotice(tr('opensky.workbench.recordingPathCopied', { path: targetPath }));
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handlePermissionAction = async (
    target: DesktopPermissionTarget,
    openOs: boolean,
  ): Promise<void> => {
    if (!canManage) return;
    setBusy(`perm:${target}`);
    setError(null);
    try {
      if (openOs) {
        const res = await openPermissionSettings(sdk, target);
        setNotice(res.guidance);
      } else {
        await requestPermission(sdk, target);
        setPermissions(await fetchPermissions(sdk));
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleToggleFloatingBar = async (): Promise<void> => {
    setBusy('bar');
    setError(null);
    try {
      const res = await submitCommand(sdk, {
        text: '/bar toggle',
        locale: activeLocale,
        source: 'workbench',
        session_id: null,
        display_id: null,
        window_only: null,
      });
      if (res.message) setNotice(res.message);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleEmergencyStop = async (): Promise<void> => {
    setBusy('stop');
    try {
      const res = await triggerEmergencyStop(sdk);
      if (res.status) setStatus(res.status);
      setNotice(tr('opensky.bar.stopped'));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const onboardingSteps = [
    {
      id: 'desktop',
      label: 'Desktop runtime mounted',
      ok: Boolean(status?.mounted),
    },
    {
      id: 'diagnostics',
      label: 'Desktop drivers and permissions verified',
      ok: Boolean(diagnostics?.all_ok),
    },
    {
      id: 'display',
      label: 'Target display detected',
      ok: displays.length > 0,
    },
    {
      id: 'model',
      label: status?.model_bound
        ? `Vision/text model bound (${status.active_model ?? 'active'})`
        : 'Offline LocalCommands ready (optional Host model unbound)',
      ok: true,
    },
  ];

  return (
    <div className="opensky-page" data-testid="opensky-workbench">
      <header className="opensky-header">
        <div className="opensky-title-group">
          <Sparkles size={18} />
          <div>
            <h2>{tr('opensky.title')}</h2>
            <p className="opensky-muted">{tr('opensky.subtitle')}</p>
          </div>
        </div>
        <div className="opensky-header-actions">
          <button
            type="button"
            className="btn sm"
            data-testid="opensky-toggle-bar"
            disabled={busy !== null}
            onClick={() => void handleToggleFloatingBar()}
          >
            <Sparkles size={13} />
            {tr('opensky.workbench.floatingBar')}
          </button>
          <button
            type="button"
            className="btn sm"
            disabled={busy !== null}
            onClick={() => void refreshAll()}
          >
            <RefreshCw size={13} />
            {tr('opensky.workbench.refresh')}
          </button>
          <button
            type="button"
            className="btn danger sm"
            disabled={busy === 'stop'}
            onClick={() => void handleEmergencyStop()}
          >
            <OctagonAlert size={13} />
            {tr('opensky.bar.stop')}
          </button>
        </div>
      </header>

      {notice && (
        <div className="opensky-notice" role="status" data-testid="opensky-workbench-notice">
          {notice}
        </div>
      )}
      {error && (
        <div className="opensky-error" role="alert" data-testid="opensky-workbench-error">
          <AlertTriangle size={14} />
          <span>{error}</span>
        </div>
      )}

      <section className="opensky-card" data-testid="opensky-onboarding">
        <div className="opensky-card-header">
          <h3>{tr('opensky.workbench.onboardingTitle')}</h3>
          <span className={diagnostics?.all_ok ? 'pill ok' : 'pill warn'}>
            {diagnostics?.all_ok
              ? tr('opensky.workbench.healthy')
              : tr('opensky.workbench.issuesFound')}
          </span>
        </div>
        <p className="opensky-muted">{tr('opensky.workbench.onboardingSubtitle')}</p>
        <ul className="opensky-checklist">
          {onboardingSteps.map((step) => (
            <li key={step.id} className="opensky-check-item">
              {step.ok ? (
                <CheckCircle2 size={14} className="opensky-icon-ok" />
              ) : (
                <AlertTriangle size={14} className="opensky-icon-warn" />
              )}
              <span>{step.label}</span>
            </li>
          ))}
        </ul>
      </section>

      <section className="opensky-card" data-testid="opensky-workflows-section">
        <div className="opensky-card-header">
          <h3>{tr('opensky.workbench.workflows')}</h3>
          <button
            type="button"
            className="btn sm"
            data-testid="opensky-toggle-create-workflow"
            disabled={!canManage}
            onClick={() => setShowCreateForm((v) => !v)}
          >
            <Plus size={13} />
            {tr('opensky.workbench.createWorkflow')}
          </button>
        </div>

        {showCreateForm && canManage && (
          <form className="opensky-subform" onSubmit={(e) => void handleCreateWorkflow(e)}>
            <input
              type="text"
              className="text-input"
              placeholder={tr('opensky.workbench.workflowName')}
              value={wfName}
              onChange={(e) => setWfName(e.target.value)}
            />
            <input
              type="text"
              className="text-input"
              placeholder={tr('opensky.workbench.workflowDesc')}
              value={wfDesc}
              onChange={(e) => setWfDesc(e.target.value)}
            />
            <textarea
              className="text-area mono"
              rows={3}
              placeholder={tr('opensky.workbench.workflowLines')}
              value={wfLines}
              onChange={(e) => setWfLines(e.target.value)}
            />
            <button
              type="submit"
              className="btn primary sm"
              data-testid="opensky-create-workflow-submit"
              disabled={!canManage || busy !== null}
            >
              {tr('opensky.workbench.createWorkflow')}
            </button>
          </form>
        )}

        {workflows.length === 0 ? (
          <p className="opensky-muted">{tr('opensky.workbench.noWorkflows')}</p>
        ) : (
          <ul className="opensky-list">
            {workflows.map((wf) => (
              <li key={wf.id} className="opensky-list-row" data-testid={`opensky-workflow-${wf.id}`}>
                <div className="opensky-list-main">
                  <div className="opensky-row-title">
                    <strong>{wf.name}</strong>
                    <span className="pill">{wf.steps.length} steps</span>
                  </div>
                  {wf.description && <p className="opensky-muted">{wf.description}</p>}
                  {wf.variables.length > 0 && (
                    <div className="opensky-var-grid">
                      {wf.variables.map((variable) => (
                        <label key={variable} className="opensky-var-field">
                          <span className="mono">{`{{${variable}}}`}</span>
                          <input
                            type="text"
                            className="text-input"
                            data-testid={`opensky-workflow-var-${wf.id}-${variable}`}
                            value={varValues[wf.id]?.[variable] ?? ''}
                            onChange={(e) =>
                              setVarValues((prev) => ({
                                ...prev,
                                [wf.id]: {
                                  ...(prev[wf.id] ?? {}),
                                  [variable]: e.target.value,
                                },
                              }))
                            }
                          />
                        </label>
                      ))}
                    </div>
                  )}
                </div>
                <div className="opensky-row-actions">
                  <button
                    type="button"
                    className="btn primary sm"
                    data-testid={`opensky-run-workflow-${wf.id}`}
                    disabled={busy !== null}
                    onClick={() => void handleRunWorkflow(wf)}
                  >
                    <Play size={12} />
                    {tr('opensky.workbench.runWorkflow')}
                  </button>
                  <button
                    type="button"
                    className="btn ghost sm"
                    data-testid={`opensky-delete-workflow-${wf.id}`}
                    disabled={!canManage || busy !== null}
                    onClick={() => void handleDeleteWorkflow(wf.id)}
                  >
                    <Trash2 size={12} />
                    {tr('opensky.workbench.deleteWorkflow')}
                  </button>
                </div>
              </li>
            ))}
          </ul>
        )}

        <div className="opensky-learning-box">
          <h4>{tr('opensky.workbench.learningTitle')}</h4>
          <div className="opensky-inline-controls">
            <input
              type="text"
              className="text-input"
              placeholder="workflow-slug"
              disabled={!canManage}
              value={lessonName}
              onChange={(e) => setLessonName(e.target.value)}
            />
            <button
              type="button"
              className="btn sm"
              data-testid="opensky-learning-start-btn"
              disabled={!canManage || busy !== null || !lessonName.trim()}
              onClick={() => void handleStartLearning()}
            >
              {tr('opensky.workbench.startLearning')}
            </button>
            <button
              type="button"
              className="btn sm"
              disabled={busy !== null}
              onClick={() => void handleReviewLearning()}
            >
              {tr('opensky.workbench.reviewLearning')}
            </button>
            {lesson?.active && (
              <>
                <button
                  type="button"
                  className="btn primary sm"
                  data-testid="opensky-learning-save-btn"
                  disabled={!canManage || busy !== null}
                  onClick={() => void handleSaveLearning()}
                >
                  {tr('opensky.workbench.saveLearning')}
                </button>
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={busy !== null}
                  onClick={() => void handleCancelLearning()}
                >
                  {tr('opensky.workbench.cancelLearning')}
                </button>
              </>
            )}
          </div>
          {lesson?.active && (
            <div className="opensky-lesson-draft mono">
              {lesson.steps.length > 0 ? lesson.steps.join('\n') : '(no steps recorded yet)'}
            </div>
          )}
        </div>
      </section>

      <section className="opensky-card" data-testid="opensky-diagnostics-section">
        <div className="opensky-card-header">
          <div className="opensky-inline-title">
            <Activity size={15} />
            <h3>{tr('opensky.workbench.diagnostics')}</h3>
            {diagnostics && <span className="pill mono">{diagnostics.platform}</span>}
          </div>
          <button
            type="button"
            className="btn sm"
            data-testid="opensky-run-diagnostics-btn"
            disabled={busy === 'diagnostics'}
            onClick={() => void handleRunDiagnostics()}
          >
            <RefreshCw size={12} />
            {tr('opensky.workbench.runDiagnostics')}
          </button>
        </div>

        <ul className="opensky-list">
          {(diagnostics?.items ?? []).map((item) => (
            <li key={item.name} className="opensky-list-row">
              <div className="opensky-row-title">
                <span className="mono">{item.name}</span>
                <span className={item.ok ? 'pill ok' : item.skipped ? 'pill warn' : 'pill err'}>
                  {item.ok ? 'ok' : item.skipped ? 'skipped' : 'fail'}
                </span>
              </div>
              <span className="opensky-muted">{item.detail}</span>
            </li>
          ))}
        </ul>
      </section>

      <WorkbenchEnvSection
        tr={tr}
        canManage={canManage}
        busy={busy}
        recordingActive={Boolean(status?.recording_active)}
        recordingSeconds={recordingSeconds}
        displays={displays}
        windowLock={windowLock}
        recordings={recordings}
        permissions={permissions}
        onToggleWindowLock={handleToggleWindowLock}
        onSelectDisplay={handleSelectDisplay}
        onRecordingSecondsChange={setRecordingSeconds}
        onToggleRecording={handleRecordingToggle}
        onRevealRecording={handleRevealRecording}
        onPermissionAction={handlePermissionAction}
      />
    </div>
  );
}
