import { useEffect, useState } from 'react';
import { Code2, Edit3, FileText, Save, X } from 'lucide-react';
import type { SkillDetailDto } from '@agistack/skills-rules-contracts/generated/SkillDetailDto';
import type { UpsertSkillRequest } from '@agistack/skills-rules-contracts/generated/UpsertSkillRequest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { createSkillsT } from './locale';

function stripFrontmatter(raw: string): string {
  const normalized = raw.replace(/\r\n/g, '\n');
  if (!normalized.startsWith('---\n')) return normalized;
  const end = normalized.indexOf('\n---', 4);
  if (end === -1) return normalized;
  return normalized.slice(end + 4).replace(/^\n+/, '');
}

export function SkillDetailDrawer({
  skillName,
  routes,
  Markdown,
  locale,
  onClose,
  onSaved,
}: {
  skillName: string;
  routes: PluginUiSdk['routes'];
  Markdown?: PluginUiSdk['ui']['Markdown'];
  locale: string;
  onClose: () => void;
  onSaved: (detail: SkillDetailDto) => void;
}) {
  const tr = createSkillsT(locale);
  const [detail, setDetail] = useState<SkillDetailDto | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [editing, setEditing] = useState(false);
  const [showRaw, setShowRaw] = useState(false);
  const [draft, setDraft] = useState('');
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    setEditing(false);
    setShowRaw(false);
    void routes
      .fetch<SkillDetailDto>(`/skills/${encodeURIComponent(skillName)}`)
      .then((res) => {
        if (!cancelled) {
          setDetail(res);
          setDraft(res.content);
        }
      })
      .catch((err) => {
        if (!cancelled) setError(tr('loadDetailFailed', { err: String(err) }));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [routes, skillName]);

  useEffect(() => {
    const onKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [onClose]);

  const handleSave = async () => {
    if (!detail) return;
    setSaving(true);
    setError(null);
    try {
      const payload: UpsertSkillRequest = {
        name: detail.summary.name,
        content: draft,
        expected_revision: detail.revision,
      };
      const saved = await routes.fetch<SkillDetailDto>('/skills', {
        method: 'POST',
        body: JSON.stringify(payload),
      });
      setDetail(saved);
      setDraft(saved.content);
      setEditing(false);
      onSaved(saved);
    } catch (err) {
      setError(tr('saveFailed', { err: String(err) }));
    } finally {
      setSaving(false);
    }
  };

  const baseText = (() => {
    const base = detail?.summary.resource_base;
    if (!base) return null;
    if (base.kind === 'directory') {
      return base.host ? `${base.path} (${base.host})` : base.path;
    }
    if (base.kind === 'url') return base.url;
    return base.description;
  })();

  const renderedBody = detail ? stripFrontmatter(detail.content) : '';

  return (
    <section
      className="card"
      role="dialog"
      aria-label={skillName}
      data-testid="skill-detail-drawer"
      style={{ borderColor: 'var(--border-strong)' }}
    >
      <div className="card-title">
        <span className="card-title-left">
          <FileText size={15} />
          <span className="mono">{skillName}</span>
          {detail?.summary.source_scope && (
            <span className="pill neutral">{detail.summary.source_scope}</span>
          )}
          {detail?.summary.version && (
            <span className="pill neutral mono">v{detail.summary.version}</span>
          )}
        </span>
        <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
          {detail && !editing && Markdown && (
            <button
              type="button"
              className="btn sm"
              data-testid="skill-detail-mode-toggle"
              onClick={() => setShowRaw((v) => !v)}
            >
              <Code2 size={12} />
              {showRaw ? tr('viewMarkdown') : tr('viewRaw')}
            </button>
          )}
          {detail?.editable && !editing && (
            <button
              type="button"
              className="btn sm"
              onClick={() => setEditing(true)}
            >
              <Edit3 size={12} />
              {tr('editSkill')}
            </button>
          )}
          <button
            type="button"
            className="btn sm"
            aria-label={tr('closeDrawer')}
            onClick={onClose}
          >
            <X size={12} />
            {tr('closeDrawer')}
          </button>
        </div>
      </div>

      {loading && <div className="card-subtitle">{tr('loadingDetail')}</div>}
      {error && (
        <div className="pill err" role="alert">
          {error}
        </div>
      )}

      {detail && !loading && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
          <div className="card-subtitle">{detail.summary.description}</div>

          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, fontSize: 12 }}>
            {detail.summary.invocation && !detail.summary.invocation.model_invocable && (
              <span className="pill warn">{tr('userOnlyBadge')}</span>
            )}
            {detail.summary.invocation && !detail.summary.invocation.user_invocable && (
              <span className="pill neutral">{tr('modelOnlyBadge')}</span>
            )}
            {baseText && (
              <span className="pill neutral mono" title={tr('resourceBaseLabel')}>
                {tr('resourceBaseLabel')}: {baseText}
              </span>
            )}
          </div>

          {detail.summary.allowed_tools.length > 0 && (
            <div style={{ fontSize: 12 }}>
              <span style={{ color: 'var(--text-muted)', marginRight: 6 }}>
                {tr('allowedToolsLabel')}:
              </span>
              <span className="mono">{detail.summary.allowed_tools.join(', ')}</span>
            </div>
          )}

          <div style={{ fontSize: 12 }}>
            <div style={{ color: 'var(--text-muted)', marginBottom: 4 }}>
              {tr('bundledResourcesLabel')} ({detail.summary.resources.length})
            </div>
            {detail.summary.resources.length === 0 ? (
              <span style={{ color: 'var(--text-muted)' }}>{tr('noResources')}</span>
            ) : (
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                {detail.summary.resources.map((r) => (
                  <span key={r} className="pill neutral mono">
                    {r}
                  </span>
                ))}
              </div>
            )}
          </div>

          {editing ? (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              <textarea
                aria-label={tr('skillContentLabel')}
                className="mono"
                rows={12}
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                style={{
                  width: '100%',
                  padding: 10,
                  borderRadius: 6,
                  border: '1px solid var(--border-strong)',
                  background: 'var(--bg-surface)',
                  color: 'var(--text-primary)',
                  fontSize: 12,
                }}
              />
              <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end' }}>
                <button
                  type="button"
                  className="btn sm"
                  onClick={() => {
                    setDraft(detail.content);
                    setEditing(false);
                  }}
                >
                  {tr('cancel')}
                </button>
                <button
                  type="button"
                  className="btn sm primary"
                  disabled={saving}
                  onClick={() => void handleSave()}
                >
                  <Save size={12} />
                  {saving ? tr('saving') : tr('saveSkill')}
                </button>
              </div>
            </div>
          ) : Markdown && !showRaw ? (
            <div
              data-testid="skill-detail-markdown"
              style={{
                padding: 12,
                borderRadius: 6,
                border: '1px solid var(--border-hairline)',
                background: 'var(--bg-surface)',
                maxHeight: 320,
                overflow: 'auto',
                fontSize: 13,
              }}
            >
              <Markdown text={renderedBody || detail.content} />
            </div>
          ) : (
            <pre
              className="mono"
              data-testid="skill-detail-raw"
              style={{
                margin: 0,
                padding: 10,
                borderRadius: 6,
                border: '1px solid var(--border-hairline)',
                background: 'var(--bg-surface)',
                fontSize: 12,
                maxHeight: 280,
                overflow: 'auto',
                whiteSpace: 'pre-wrap',
              }}
            >
              {detail.content}
            </pre>
          )}
        </div>
      )}
    </section>
  );
}
