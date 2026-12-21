import { useCallback, useEffect, useState } from 'react';
import { BookOpen, FileCode2, RefreshCw } from 'lucide-react';
import { useI18n, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { lookupSkillsMessage, type SkillsMessageKey } from './locale';
import { useSkillRoutes } from './SkillsProvider';
import type { ProjectRuleDto } from '@agistack/skills-rules-contracts/generated/ProjectRuleDto';
import type { SkillSummaryDto } from '@agistack/skills-rules-contracts/generated/SkillSummaryDto';
import type { ToggleSkillRequest } from '@agistack/skills-rules-contracts/generated/ToggleSkillRequest';

export function SkillsPanel({ sdk, rescan, countWorkflows }: {
  sdk?: PluginUiSdk;
  rescan?: () => Promise<void>;
  countWorkflows?: () => Promise<number>;
}) {
  const providerRoutes = useSkillRoutes();
  const skillRoutes = providerRoutes ?? sdk?.routes ?? null;
  const i18n = useI18n();
  const tr = useCallback(
    (key: SkillsMessageKey, params?: Record<string, string | number>): string => {
      const hostVal = i18n.t(key, params);
      if (hostVal !== key) return hostVal;
      return lookupSkillsMessage(i18n.locale, key, params);
    },
    [i18n],
  );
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
      const [{ sk, rl }, workflows] = await Promise.all([
        load(),
        countWorkflows ? countWorkflows().catch(() => 0) : Promise.resolve(0),
      ]);
      setStatus(
        tr('skills.rescanSuccess', {
          skills: sk.length,
          workflows,
          rules: rl.length,
        }),
      );
    } catch (err) {
      setStatus(tr('skills.rescanFailed', { error: String(err) }));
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
      setStatus(
        updated.enabled
          ? tr('skills.toggledEnabled', { name })
          : tr('skills.toggledDisabled', { name }),
      );
    } catch (err) {
      setStatus(tr('skills.toggleFailed', { error: String(err) }));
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
            {tr('skills.rulesTitle')}
          </span>
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span className="pill">{tr('skills.rulesActiveCount', { count: rules.length })}</span>
            <button
              type="button"
              className="btn sm"
              disabled={rescanBusy || !rescan}
              onClick={() => void handleRescanWorkspace()}
              title={tr('skills.rescanTooltip')}
            >
              <RefreshCw size={12} />
              {rescanBusy ? tr('skills.scanning') : tr('skills.rescanWorkspace')}
            </button>
          </div>
        </div>
        {rules.length === 0 ? (
          <div className="empty-state">{tr('skills.rulesEmpty')}</div>
        ) : (
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            {rules.map((r) => (
              <span key={r.path} className="pill ok" title={r.path}>
                {tr('skills.ruleSize', { name: r.name, bytes: r.byte_len })}
              </span>
            ))}
          </div>
        )}
      </section>

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <BookOpen size={15} />
            {tr('skills.sectionTitle')}
          </span>
          <span className="count-badge">{skills.length}</span>
        </div>
        {skills.length === 0 ? (
          <div className="empty-state">{tr('skills.empty')}</div>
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
                      aria-label={tr('skills.enableAria', { name: sk.name })}
                      checked={sk.enabled}
                      onChange={(e) => void handleToggleSkill(sk.name, e.target.checked)}
                    />
                    <span className="toggle-track" aria-hidden="true">
                      <span className="toggle-thumb" />
                    </span>
                    <span>{sk.enabled ? tr('skills.enabled') : tr('skills.disabled')}</span>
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
                  <span>{tr('skills.resourcesCount', { count: sk.resources.length })}</span>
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
