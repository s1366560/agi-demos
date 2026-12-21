import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { AlertTriangle, BookOpen, Eye, FileCode2, Plus, RefreshCw, Search } from 'lucide-react';
import type { PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import type { ProjectRuleDto } from '@agistack/skills-rules-contracts/generated/ProjectRuleDto';
import type { SkillDetailDto } from '@agistack/skills-rules-contracts/generated/SkillDetailDto';
import type { SkillSummaryDto } from '@agistack/skills-rules-contracts/generated/SkillSummaryDto';
import type { ToggleSkillRequest } from '@agistack/skills-rules-contracts/generated/ToggleSkillRequest';
import type { UpsertSkillRequest } from '@agistack/skills-rules-contracts/generated/UpsertSkillRequest';
import { SkillsProvider, useSkillWorkspace } from './SkillsProvider';
import { SkillDetailDrawer } from './SkillDetailDrawer';
import { createSkillsT } from './locale';

type FilterKind = 'all' | 'workspace' | 'user' | 'user_only';

interface ScanDiagnostics {
  read_errors?: number;
  oversized?: number;
  truncated?: number;
  invalid_frontmatter?: number;
}

function parseScanHeader(headers?: Headers): ScanDiagnostics | null {
  const raw = headers?.get('x-agistack-skills-scan');
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as ScanDiagnostics;
    if (
      (parsed.oversized ?? 0) > 0 ||
      (parsed.invalid_frontmatter ?? 0) > 0 ||
      (parsed.read_errors ?? 0) > 0 ||
      (parsed.truncated ?? 0) > 0
    ) {
      return parsed;
    }
    return null;
  } catch {
    return null;
  }
}

function skillTemplate(name: string): string {
  const safe = name.trim() || 'my-skill';
  return [
    '---',
    `name: ${safe}`,
    'description: Concise description of when to use this skill',
    '---',
    '',
    `# ${safe}`,
    '',
    'Step-by-step instructions for this skill.',
  ].join('\n');
}

type PanelProps = {
  rescan?: () => Promise<void>;
  countWorkflows?: () => Promise<number>;
};

export function SkillsPanel(props: PanelProps) {
  const workspace = useSkillWorkspace();
  if (!workspace) return null;
  return <Panel {...props} workspace={workspace} />;
}

const noopRuntime = {
  notify: () => {},
  navigate: () => {},
  setConnectionStatus: () => {},
  setRuntimeError: () => {},
  setActiveScopeKey: () => {},
};

export function SkillsSettingsView({ sdk }: PluginSettingsViewProps) {
  const existing = useSkillWorkspace();
  const reload = useCallback(async () => {
    await sdk.routes.fetch('/reload', { method: 'POST', body: '{}' });
  }, [sdk.routes]);
  const panel = <SkillsPanel rescan={reload} />;
  if (existing) {
    return <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>{panel}</div>;
  }
  return (
    <SkillsProvider sdk={sdk} hostRuntime={noopRuntime}>
      <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>{panel}</div>
    </SkillsProvider>
  );
}

function Panel({
  rescan,
  countWorkflows,
  workspace,
}: PanelProps & {
  workspace: NonNullable<ReturnType<typeof useSkillWorkspace>>;
}) {
  const { owner, issue, skillsRevision, report, text, zh } = workspace;
  const routes = owner.sdk.routes;
  const locale = zh ? 'zh-CN' : 'en';
  const tr = useMemo(() => createSkillsT(locale), [locale]);
  const [skills, setSkills] = useState<SkillSummaryDto[]>([]);
  const [rules, setRules] = useState<ProjectRuleDto[]>([]);
  const [scanDiagnostics, setScanDiagnostics] = useState<ScanDiagnostics | null>(null);
  const [status, setStatus] = useState<string>();
  const [busy, setBusy] = useState<'read' | 'rescan' | 'toggle' | null>('read');
  const [ready, setReady] = useState<typeof owner>();
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<FilterKind>('all');
  const [selectedSkill, setSelectedSkill] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [newName, setNewName] = useState('');
  const [newContent, setNewContent] = useState(() => skillTemplate('my-skill'));
  const [createBusy, setCreateBusy] = useState(false);

  const load = useCallback(async () => {
    const reading = (owner.reading = Symbol());
    const current = () => owner.active && owner.reading === reading;
    setBusy('read');
    setStatus(undefined);
    try {
      if (owner.writing) await owner.writing;
      if (!current()) return;
      const skillsPromise = routes.fetchWithHeaders
        ? routes.fetchWithHeaders<SkillSummaryDto[]>('/skills')
        : routes.fetch<SkillSummaryDto[]>('/skills').then((data) => ({ data, headers: new Headers() }));
      const [skRes, rl] = await Promise.all([
        skillsPromise,
        routes.fetch<ProjectRuleDto[]>('/rules'),
      ]);
      if (!current()) return;
      const sk = skRes.data;
      setSkills(sk);
      setScanDiagnostics(parseScanHeader(skRes.headers));
      setRules(rl);
      setReady(owner);
      report();
      return { sk, rl };
    } catch {
      if (current()) report('read');
    } finally {
      if (current()) setBusy(null);
    }
  }, [routes, report, owner]);

  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    void load();
    return () => {
      mounted.current = false;
    };
  }, [load]);

  const lastRevision = useRef(skillsRevision);
  useEffect(() => {
    if (skillsRevision === lastRevision.current) return;
    lastRevision.current = skillsRevision;
    if (!busy && !issue && !creating && !selectedSkill) {
      void load();
    }
  }, [skillsRevision, busy, issue, creating, selectedSkill, load]);

  const blocked = !!busy || !!issue;
  function write(kind: 'rescan' | 'toggle', run: () => Promise<void>) {
    if (blocked || !owner.active || owner.writing || owner.raised) return;
    owner.reading = undefined;
    setBusy(kind);
    setStatus(undefined);
    owner.writing = run()
      .then(
        () => true,
        () => {
          report(kind);
          return false;
        },
      )
      .finally(() => {
        owner.writing = undefined;
        if (owner.active) setBusy(null);
      });
    return owner.writing;
  }

  const handleRescanWorkspace = async () => {
    if (!rescan) return;
    const scanned = await write('rescan', rescan);
    if (!scanned || !mounted.current || !owner.active) return;
    const [data, workflows] = await Promise.all([
      load(),
      countWorkflows ? countWorkflows().catch(() => null) : Promise.resolve(null),
    ]);
    if (!data || !owner.active) return;
    const { sk, rl } = data;
    setStatus(
      zh
        ? `工作区已重新扫描，找到 ${sk.length} 项技能${workflows == null ? '' : '、' + workflows + ' 个工作流'}、${rl.length} 项项目规则。`
        : `Workspace rescanned: ${sk.length} skills, ${workflows == null ? '' : workflows + ' workflows, '}${rl.length} project rules.`,
    );
  };

  const handleToggleSkill = (name: string, enabled: boolean) => {
    write('toggle', async () => {
      const updated = await routes.fetch<SkillSummaryDto>(
        `/skills/${encodeURIComponent(name)}`,
        { method: 'PUT', body: JSON.stringify({ enabled } satisfies ToggleSkillRequest) },
      );
      if (!owner.active) return;
      setSkills((prev) =>
        prev.map((s) =>
          s.name === name
            ? {
                ...s,
                ...updated,
                resources: Array.isArray(updated.resources) ? updated.resources : s.resources,
              }
            : s,
        ),
      );
      setStatus(
        zh
          ? `技能“${name}”已${updated.enabled ? '启用' : '停用'}。`
          : `Skill "${name}" ${updated.enabled ? 'enabled' : 'disabled'}.`,
      );
    });
  };

  const handleCreateSkill = async () => {
    if (blocked) return;
    const trimmed = newName.trim();
    if (!trimmed) return;
    setCreateBusy(true);
    try {
      const payload: UpsertSkillRequest = {
        name: trimmed,
        content: newContent,
      };
      const created = await routes.fetch<SkillDetailDto>('/skills', {
        method: 'POST',
        body: JSON.stringify(payload),
      });
      if (!owner.active) return;
      setCreating(false);
      setNewName('');
      setNewContent(skillTemplate('my-skill'));
      await load();
      setSelectedSkill(created.summary.name);
      setStatus(tr('saveDone', { name: created.summary.name }));
    } catch (err) {
      if (owner.active) setStatus(tr('saveFailed', { err: String(err) }));
    } finally {
      if (owner.active) setCreateBusy(false);
    }
  };

  const visibleSkills = useMemo(() => {
    const q = query.trim().toLowerCase();
    return skills.filter((sk) => {
      if (
        filter === 'workspace' &&
        !sk.source_scope.startsWith('workspace') &&
        sk.source_scope !== 'project'
      ) {
        return false;
      }
      if (filter === 'user' && !sk.source_scope.startsWith('user')) {
        return false;
      }
      if (filter === 'user_only' && sk.invocation?.model_invocable !== false) {
        return false;
      }
      if (!q) return true;
      return (
        sk.name.toLowerCase().includes(q) ||
        (sk.description ?? '').toLowerCase().includes(q) ||
        sk.source_scope.toLowerCase().includes(q)
      );
    });
  }, [filter, query, skills]);

  const warning = issue && (
    <div className="card" role="alert">
      <span>{text[issue]}</span>{' '}
      <button className="btn sm" type="button" disabled={!!busy} onClick={() => void load()}>
        <RefreshCw size={12} />
        {text.refresh}
      </button>
    </div>
  );
  if (ready !== owner) return warning ?? null;

  return (
    <>
      {warning}
      {status && (
        <div>
          <span className="pill neutral" role="status">
            {status}
          </span>
        </div>
      )}

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <FileCode2 size={15} />
            {tr('rulesTitle')}
          </span>
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span className="pill">{tr('activeCount', { count: rules.length })}</span>
            <button
              type="button"
              className="btn sm"
              disabled={blocked || !rescan}
              onClick={() => void handleRescanWorkspace()}
              title={tr('rescanTooltip')}
            >
              <RefreshCw size={12} />
              {busy === 'rescan' ? tr('scanning') : tr('rescanWorkspace')}
            </button>
          </div>
        </div>
        {rules.length === 0 ? (
          <div className="empty-state">{tr('rulesEmpty')}</div>
        ) : (
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            {rules.map((r) => (
              <span key={r.path} className="pill ok" title={r.path}>
                {tr('ruleSize', { name: r.name, bytes: r.byte_len })}
              </span>
            ))}
          </div>
        )}
      </section>

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <BookOpen size={15} />
            {tr('skillsTitle')}
          </span>
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span className="count-badge">
              {tr('enabledSummary', {
                enabled: skills.filter((skill) => skill.enabled).length,
                total: skills.length,
              })}
            </span>
            <button
              type="button"
              className="btn sm"
              disabled={blocked}
              onClick={() => {
                setCreating((v) => !v);
                setSelectedSkill(null);
              }}
            >
              <Plus size={12} />
              {tr('newSkill')}
            </button>
          </div>
        </div>

        {scanDiagnostics && (
          <div
            className="sub-card"
            role="status"
            data-testid="skills-scan-diagnostics"
            style={{
              display: 'flex',
              alignItems: 'center',
              flexWrap: 'wrap',
              gap: 8,
              marginBottom: 12,
              borderColor: 'var(--warning-border)',
            }}
          >
            <AlertTriangle size={14} style={{ color: 'var(--warning-text)' }} />
            <strong style={{ fontSize: 12 }}>{tr('scanIssuesTitle')}:</strong>
            {(scanDiagnostics.invalid_frontmatter ?? 0) > 0 && (
              <span className="pill warn">
                {tr('scanInvalidFrontmatter', { count: scanDiagnostics.invalid_frontmatter ?? 0 })}
              </span>
            )}
            {(scanDiagnostics.oversized ?? 0) > 0 && (
              <span className="pill warn">
                {tr('scanOversized', { count: scanDiagnostics.oversized ?? 0 })}
              </span>
            )}
            {(scanDiagnostics.read_errors ?? 0) > 0 && (
              <span className="pill err">
                {tr('scanReadErrors', { count: scanDiagnostics.read_errors ?? 0 })}
              </span>
            )}
            {(scanDiagnostics.truncated ?? 0) > 0 && (
              <span className="pill neutral">
                {tr('scanTruncated', { count: scanDiagnostics.truncated ?? 0 })}
              </span>
            )}
          </div>
        )}

        {creating && (
          <div
            className="sub-card"
            data-testid="skill-create-form"
            style={{ display: 'flex', flexDirection: 'column', gap: 8, marginBottom: 12 }}
          >
            <strong>{tr('createSkillTitle')}</strong>
            <input
              type="text"
              aria-label={tr('createSkillTitle')}
              placeholder={tr('skillNamePlaceholder')}
              value={newName}
              onChange={(e) => {
                const next = e.target.value;
                setNewName(next);
                if (newContent.includes('Concise description of when to use this skill')) {
                  setNewContent(skillTemplate(next));
                }
              }}
              style={{
                padding: '6px 10px',
                borderRadius: 6,
                border: '1px solid var(--border-strong)',
                background: 'var(--bg-surface)',
                color: 'var(--text-primary)',
                fontSize: 13,
              }}
            />
            <textarea
              aria-label={tr('skillContentLabel')}
              className="mono"
              rows={8}
              value={newContent}
              onChange={(e) => setNewContent(e.target.value)}
              style={{
                padding: 8,
                borderRadius: 6,
                border: '1px solid var(--border-strong)',
                background: 'var(--bg-surface)',
                color: 'var(--text-primary)',
                fontSize: 12,
              }}
            />
            <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end' }}>
              <button type="button" className="btn sm" onClick={() => setCreating(false)}>
                {tr('cancel')}
              </button>
              <button
                type="button"
                className="btn sm primary"
                disabled={blocked || createBusy || !newName.trim()}
                onClick={() => void handleCreateSkill()}
              >
                {createBusy ? tr('saving') : tr('saveSkill')}
              </button>
            </div>
          </div>
        )}

        {skills.length > 0 && (
          <div
            style={{
              display: 'flex',
              flexWrap: 'wrap',
              alignItems: 'center',
              gap: 8,
              marginBottom: 12,
            }}
          >
            <div
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                gap: 6,
                flex: '1 1 200px',
                padding: '4px 8px',
                borderRadius: 6,
                border: '1px solid var(--border-hairline)',
                background: 'var(--bg-surface)',
              }}
            >
              <Search size={13} style={{ color: 'var(--text-muted)' }} />
              <input
                type="search"
                aria-label={tr('searchPlaceholder')}
                placeholder={tr('searchPlaceholder')}
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                style={{
                  border: 'none',
                  outline: 'none',
                  background: 'transparent',
                  color: 'var(--text-primary)',
                  fontSize: 12,
                  width: '100%',
                }}
              />
            </div>
            {(
              [
                ['all', tr('filterAll')],
                ['workspace', tr('filterWorkspace')],
                ['user', tr('filterUser')],
                ['user_only', tr('filterUserOnly')],
              ] as const
            ).map(([key, label]) => (
              <button
                key={key}
                type="button"
                className={`btn sm ${filter === key ? 'primary' : ''}`.trim()}
                onClick={() => setFilter(key)}
              >
                {label}
              </button>
            ))}
          </div>
        )}

        {skills.length === 0 ? (
          <div className="empty-state">{tr('skillsEmpty')}</div>
        ) : visibleSkills.length === 0 ? (
          <div className="empty-state">{tr('noSearchMatches')}</div>
        ) : (
          <div className="panel-grid-2">
            {visibleSkills.map((sk) => {
              const resourceCount = Array.isArray(sk.resources) ? sk.resources.length : 0;
              const userOnly = sk.invocation?.model_invocable === false;
              const modelOnly = sk.invocation?.user_invocable === false;
              return (
                <article key={sk.name} className="sub-card">
                  <div
                    style={{
                      display: 'flex',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      gap: 8,
                    }}
                  >
                    <div
                      style={{
                        display: 'inline-flex',
                        alignItems: 'center',
                        gap: 6,
                        flexWrap: 'wrap',
                      }}
                    >
                      <strong>{sk.name}</strong>
                      <span
                        className={
                          sk.source_scope.startsWith('user') ? 'pill neutral' : 'pill violet'
                        }
                      >
                        {sk.source_scope}
                      </span>
                      {userOnly && <span className="pill warn">{tr('userOnlyBadge')}</span>}
                      {modelOnly && <span className="pill neutral">{tr('modelOnlyBadge')}</span>}
                    </div>
                    <label className="toggle-switch toggle-switch-labeled">
                      <input
                        type="checkbox"
                        aria-label={tr('enableSkillAria', { name: sk.name })}
                        checked={sk.enabled}
                        disabled={blocked}
                        onChange={(e) => void handleToggleSkill(sk.name, e.target.checked)}
                      />
                      <span className="toggle-track" aria-hidden="true">
                        <span className="toggle-thumb" />
                      </span>
                      <span>{sk.enabled ? tr('enabled') : tr('disabled')}</span>
                    </label>
                  </div>
                  <div className="card-subtitle">{sk.description}</div>
                  <div
                    className="mono"
                    style={{
                      fontSize: 11,
                      color: 'var(--text-muted)',
                      display: 'flex',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      paddingTop: 6,
                      borderTop: '1px solid var(--border-hairline)',
                    }}
                  >
                    <span>{tr('resourcesCount', { count: resourceCount })}</span>
                    <button
                      type="button"
                      className="btn sm"
                      onClick={() => setSelectedSkill(sk.name)}
                    >
                      <Eye size={11} />
                      {tr('inspectSkill')}
                    </button>
                  </div>
                </article>
              );
            })}
          </div>
        )}
      </section>

      {selectedSkill && (
        <SkillDetailDrawer
          skillName={selectedSkill}
          routes={routes}
          Markdown={owner.sdk.ui?.Markdown}
          locale={locale}
          onClose={() => setSelectedSkill(null)}
          onSaved={(saved) => {
            setStatus(tr('saveDone', { name: saved.summary.name }));
            void load();
          }}
        />
      )}
    </>
  );
}
