import { useCallback, useEffect, useState } from 'react';
import { BookOpen, FileCode2, RefreshCw } from 'lucide-react';
import { useSkillRoutes } from './SkillsProvider';
import type { ProjectRuleDto } from '@agistack/skills-rules-contracts/generated/ProjectRuleDto';
import type { SkillSummaryDto } from '@agistack/skills-rules-contracts/generated/SkillSummaryDto';
import type { ToggleSkillRequest } from '@agistack/skills-rules-contracts/generated/ToggleSkillRequest';

export function SkillsPanel({ rescan, countWorkflows }: {
  rescan?: () => Promise<void>;
  countWorkflows: () => Promise<number>;
}) {
  const skillRoutes = useSkillRoutes();
  const [skills, setSkills] = useState<SkillSummaryDto[]>([]);
  const [rules, setRules] = useState<ProjectRuleDto[]>([]);
  const [status, setStatus] = useState<string | null>(null);
  const [rescanBusy, setRescanBusy] = useState(false);

  const load = useCallback(async () => {
    const [sk, rl] = await Promise.all([
      skillRoutes?.fetch<SkillSummaryDto[]>('/skills').catch(() => []) ?? [],
      skillRoutes?.fetch<ProjectRuleDto[]>('/rules').catch(() => []) ?? [],
    ]);
    setSkills(sk);
    setRules(rl);
    return { sk, rl };
  }, [skillRoutes]);
  useEffect(() => { void load(); }, [load]);

  const handleRescanWorkspace = async () => {
    if (!rescan) return;
    setRescanBusy(true);
    try {
      await rescan();
      const [{ sk, rl }, workflows] = await Promise.all([load(), countWorkflows().catch(() => 0)]);
      setStatus(
        `Workspace rescanned: ${sk.length} skills, ${workflows} workflows, ${rl.length} project rules.`,
      );
    } catch (err) {
      setStatus(`Workspace rescan failed: ${String(err)}`);
    } finally {
      setRescanBusy(false);
    }
  };
  const handleToggleSkill = async (name: string, enabled: boolean): Promise<void> => {
    try {
      if (!skillRoutes) return;
      const updated = await skillRoutes.fetch<SkillSummaryDto>(
        `/skills/${encodeURIComponent(name)}`,
        {
          method: 'PUT',
          body: JSON.stringify({ enabled } satisfies ToggleSkillRequest),
        },
      );
      setSkills((prev) => prev.map((s) => (s.name === name ? updated : s)));
      setStatus(`Skill "${name}" ${updated.enabled ? 'enabled' : 'disabled'}.`);
    } catch (err) {
      setStatus(`Skill toggle failed: ${String(err)}`);
    }
  };

  if (!skillRoutes) return null;
  return (
    <>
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
              disabled={rescanBusy || !rescan}
              onClick={() => void handleRescanWorkspace()}
              title="Hot-reload SKILL.md, workflows, and AGENTS.md project rules without restart"
            >
              <RefreshCw size={12} />
              {rescanBusy ? 'Scanning...' : 'Rescan Workspace'}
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
