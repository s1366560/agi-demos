import { useCallback, useEffect, useRef, useState } from 'react';
import { BookOpen, FileCode2, RefreshCw } from 'lucide-react';
import { useSkillWorkspace } from './SkillsProvider';
import type { ProjectRuleDto } from '@agistack/skills-rules-contracts/generated/ProjectRuleDto';
import type { SkillSummaryDto } from '@agistack/skills-rules-contracts/generated/SkillSummaryDto';
import type { ToggleSkillRequest } from '@agistack/skills-rules-contracts/generated/ToggleSkillRequest';

type PanelProps = {
  rescan?: () => Promise<void>;
  countWorkflows: () => Promise<number>;
};

export function SkillsPanel(props: PanelProps) {
  const workspace = useSkillWorkspace();
  if (!workspace) return null;
  return <Panel {...props} workspace={workspace} />;
}

function Panel({ rescan, countWorkflows, workspace }: PanelProps & {
  workspace: NonNullable<ReturnType<typeof useSkillWorkspace>>;
}) {
  const { owner, issue, report, text, zh } = workspace;
  const routes = owner.sdk.routes;
  const [skills, setSkills] = useState<SkillSummaryDto[]>([]);
  const [rules, setRules] = useState<ProjectRuleDto[]>([]);
  const [status, setStatus] = useState<string>();
  const [busy, setBusy] = useState<'read' | 'rescan' | 'toggle' | null>('read');
  const [ready, setReady] = useState<typeof owner>();

  const load = useCallback(async () => {
    const reading = owner.reading = Symbol();
    const current = () => owner.active && owner.reading === reading;
    setBusy('read');
    setStatus(undefined);
    try {
      if (owner.writing) await owner.writing;
      if (!current()) return;
      const [sk, rl] = await Promise.all([
        routes.fetch<SkillSummaryDto[]>('/skills'),
        routes.fetch<ProjectRuleDto[]>('/rules'),
      ]);
      if (!current()) return;
      setSkills(sk);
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
    return () => { mounted.current = false; };
  }, [load]);

  const blocked = !!busy || !!issue;
  function write(kind: 'rescan' | 'toggle', run: () => Promise<void>) {
    if (blocked || !owner.active || owner.writing || owner.raised) return;
    owner.reading = undefined;
    setBusy(kind);
    setStatus(undefined);
    owner.writing = run().then(() => true, () => {
      report(kind);
      return false;
    }).finally(() => {
      owner.writing = undefined;
      if (owner.active) setBusy(null);
    });
    return owner.writing;
  }
  const handleRescanWorkspace = async () => {
    if (!rescan) return;
    const scanned = await write('rescan', rescan);
    if (!scanned || !mounted.current || !owner.active) return;
    const [data, workflows] = await Promise.all([load(), countWorkflows().catch(() => null)]);
    if (!data || !owner.active) return;
    const { sk, rl } = data;
    setStatus(zh
      ? `工作区已重新扫描，找到 ${sk.length} 项技能${workflows == null ? '' : '、' + workflows + ' 个工作流'}、${rl.length} 项项目规则。`
      : `Workspace rescanned: ${sk.length} skills, ${workflows == null ? '' : workflows + ' workflows, '}${rl.length} project rules.`);
  };
  const handleToggleSkill = (name: string, enabled: boolean) => {
    write('toggle', async () => {
      const updated = await routes.fetch<SkillSummaryDto>(
        `/skills/${encodeURIComponent(name)}`,
        { method: 'PUT', body: JSON.stringify({ enabled } satisfies ToggleSkillRequest) },
      );
      if (!owner.active) return;
      setSkills(prev => prev.map(s => s.name === name ? updated : s));
      setStatus(zh ? `技能“${name}”已${updated.enabled ? '启用' : '停用'}。`
        : `Skill "${name}" ${updated.enabled ? 'enabled' : 'disabled'}.`);
    });
  };

  const warning = issue && <div className="card" role="alert">
    <span>{text[issue]}</span>{' '}
    <button className="btn sm" type="button" disabled={!!busy} onClick={() => void load()}>
      <RefreshCw size={12} />{text.refresh}
    </button>
  </div>;
  if (ready !== owner) return warning ?? null;
  return (
    <>
      {warning}
      {status && (
        <div>
          <span className="pill neutral" role="status">{status}</span>
        </div>
      )}
      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <FileCode2 size={15} />
            Project Rules (AGENTS.md / .agistack/rules)
          </span>
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span className="pill">{rules.length} active</span>
            <button
              type="button"
              className="btn sm"
              disabled={blocked || !rescan}
              onClick={() => void handleRescanWorkspace()}
              title="Hot-reload SKILL.md, workflows, and AGENTS.md project rules without restart"
            >
              <RefreshCw size={12} />
              {busy === 'rescan' ? (zh ? '扫描中…' : 'Scanning...') : (zh ? '重新扫描工作区' : 'Rescan Workspace')}
            </button>
          </div>
        </div>
        {rules.length === 0 ? (
          <div className="empty-state">
            No workspace rule files detected. Add `AGENTS.md` or `.agistack/rules/*.md` for
            automatic KV-cached system guidance.
          </div>
        ) : (
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            {rules.map((r) => (
              <span key={r.path} className="pill ok" title={r.path}>
                {r.name} ({r.byte_len} B)
              </span>
            ))}
          </div>
        )}
      </section>

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <BookOpen size={15} />
            Progressive Skills (SKILL.md)
          </span>
          <span className="count-badge">{skills.filter(skill => skill.enabled).length} enabled / {skills.length}</span>
        </div>
        {skills.length === 0 ? (
          <div className="empty-state">
            Place skill folders under `.agents/skills/&lt;name&gt;/SKILL.md` or
            `~/.agistack/skills/&lt;name&gt;/SKILL.md` to expose progressive on-demand instructions.
          </div>
        ) : (
          <div className="panel-grid-2">
            {skills.map((sk) => (
              <article key={sk.name} className="sub-card">
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 8,
                  }}
                >
                  <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                    <strong>{sk.name}</strong>
                    <span className={sk.source_scope === 'user' ? 'pill neutral' : 'pill violet'}>
                      {sk.source_scope}
                    </span>
                  </div>
                  <label className="toggle-switch toggle-switch-labeled">
                    <input
                      type="checkbox"
                      aria-label={`Enable skill ${sk.name}`}
                      checked={sk.enabled}
                      disabled={blocked}
                      onChange={(e) => void handleToggleSkill(sk.name, e.target.checked)}
                    />
                    <span className="toggle-track" aria-hidden="true">
                      <span className="toggle-thumb" />
                    </span>
                    <span>{sk.enabled ? 'Enabled' : 'Disabled'}</span>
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
                    paddingTop: 6,
                    borderTop: '1px solid var(--border-hairline)',
                  }}
                >
                  <span>{sk.resources.length} resources</span>
                  <span>SKILL.md</span>
                </div>
              </article>
            ))}
          </div>
        )}
      </section>
    </>
  );
}
