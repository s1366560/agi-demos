import React, { useMemo, useState } from 'react';
import { BookOpen, Sparkles } from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';
import { MarkdownBody } from '@agistack/ui-primitives';
import { extractPartialString } from './partialJson';
import { ToolCopyButton } from './ToolBlockBodies';
import { DisclosureRow } from './ToolViews';

import type { TimelineContextItem, TimelineToolItem } from './timelineExtractors';

interface ParsedSkillXml {
  name: string | null;
  resourcesNote: string | null;
  instructions: string;
}

function parseFrozenSkillContent(raw: string | undefined): ParsedSkillXml {
  if (!raw) return { name: null, resourcesNote: null, instructions: '' };
  const nameMatch = raw.match(/<skill_content\s+name="([^"]+)">/);
  const resourcesMatch = raw.match(/<skill_resources>([\s\S]*?)<\/skill_resources>/);
  const instrMatch = raw.match(/<skill_instructions>([\s\S]*?)<\/skill_instructions>/);
  return {
    name: nameMatch ? nameMatch[1] : null,
    resourcesNote: resourcesMatch ? resourcesMatch[1].trim() : null,
    instructions: instrMatch ? instrMatch[1].trim() : raw,
  };
}

/**
 * Dedicated tool row for `skill` tool calls, rendered strictly from the frozen
 * durable call arguments and tool result recorded in session history.
 */
export function SkillToolRow({
  tool,
  onOpenFile,
}: {
  tool: TimelineToolItem;
  onOpenFile?: (path: string, line?: number) => void;
}): React.JSX.Element {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);

  const isPreparing = tool.status === 'preparing';
  const isRunning = tool.status === 'running' || isPreparing;
  const isFailed = tool.status === 'failed' || tool.isError;

  const argName = useMemo(
    () => extractPartialString(tool.rawArguments, 'name')?.trim() || null,
    [tool.rawArguments],
  );
  const rawOutput = tool.outputPreview ?? '';
  const parsed = useMemo(() => parseFrozenSkillContent(rawOutput), [rawOutput]);
  const skillName = argName ?? parsed.name ?? 'skill';

  const title = isRunning
    ? t('timeline.skill.loading')
    : isFailed
      ? t('timeline.skill.failed')
      : t('timeline.skill.loaded');

  return (
    <div className="tool-item-wrap">
      <DisclosureRow
        icon={<BookOpen size={14} />}
        title={title}
        summary={<span className="mono">{skillName}</span>}
        running={isRunning}
        failed={isFailed}
        expandable={!isPreparing}
        open={!isPreparing && open}
        onToggle={() => setOpen((v) => !v)}
        testId={`timeline-skill-tool-${tool.callId}`}
        ariaLabel={`${title} ${skillName}`}
      >
        <div className="disclosure-indent-body">
          <div className="tool-block">
            <div className="tool-block-toolbar">
              <span className="mono tool-block-meta">skill · {skillName}</span>
              {parsed.instructions && <ToolCopyButton text={parsed.instructions} />}
            </div>
            {parsed.resourcesNote && (
              <div className="tool-io-section">
                <div className="tool-io-label mono">{t('timeline.skill.baseDir')}</div>
                <div className="mono" style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                  {parsed.resourcesNote}
                </div>
              </div>
            )}
            <div className="tool-io-section">
              {isFailed ? (
                <pre className="tool-io-scroll mono">{rawOutput || t('timeline.tool.noOutput')}</pre>
              ) : (
                <MarkdownBody
                  text={parsed.instructions || t('timeline.tool.noOutput')}
                  variant="compact"
                  onOpenFile={onOpenFile}
                />
              )}
            </div>
          </div>
        </div>
      </DisclosureRow>
    </div>
  );
}

interface CatalogEntryView {
  name: string;
  description: string;
}

function readCatalogEntries(meta: Record<string, unknown> | null | undefined): CatalogEntryView[] {
  const raw = meta?.entries;
  if (!Array.isArray(raw)) return [];
  const out: CatalogEntryView[] = [];
  for (const item of raw) {
    if (
      item &&
      typeof item === 'object' &&
      typeof (item as Record<string, unknown>).name === 'string' &&
      typeof (item as Record<string, unknown>).description === 'string'
    ) {
      out.push({
        name: String((item as Record<string, unknown>).name),
        description: String((item as Record<string, unknown>).description),
      });
    }
  }
  return out;
}

/**
 * Structured disclosure row for durable `skill-catalog` and `skill-invocation`
 * injected context events — reads structured `source.metadata` directly.
 */
export function SkillContextRow({
  item,
  onOpenFile,
}: {
  item: TimelineContextItem;
  onOpenFile?: (path: string, line?: number) => void;
}): React.JSX.Element {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);

  if (item.producer === 'skill-invocation') {
    const parsed = parseFrozenSkillContent(item.text);
    const name =
      (typeof item.metadata?.name === 'string' && item.metadata.name) ||
      parsed.name ||
      'skill';
    return (
      <DisclosureRow
        icon={<Sparkles size={14} />}
        title={t('timeline.skill.invokedBadge', { name })}
        open={open}
        onToggle={() => setOpen((v) => !v)}
        testId={`skill-invocation-${item.id}`}
      >
        <div className="reasoning-body-indent">
          {parsed.resourcesNote && (
            <div className="mono" style={{ fontSize: 12, color: 'var(--text-muted)', marginBottom: 6 }}>
              {parsed.resourcesNote}
            </div>
          )}
          <MarkdownBody text={parsed.instructions} variant="compact" onOpenFile={onOpenFile} />
        </div>
      </DisclosureRow>
    );
  }

  const entries = readCatalogEntries(item.metadata);
  const isUpdate = Boolean(item.metadata?.update) || item.form === 'update' || item.form === 'tombstone';
  const isIncomplete = Boolean(item.metadata?.incomplete);

  const title =
    entries.length === 0
      ? t('timeline.skill.catalogCleared')
      : isUpdate
        ? t('timeline.skill.catalogUpdated', { count: entries.length })
        : t('timeline.skill.catalogInitial', { count: entries.length });

  const summary = entries.length > 0
    ? entries.slice(0, 4).map((e) => e.name).join(', ') + (entries.length > 4 ? ` +${entries.length - 4}` : '')
    : isIncomplete
      ? t('timeline.skill.catalogIncomplete')
      : undefined;

  return (
    <DisclosureRow
      icon={<BookOpen size={14} />}
      title={title}
      summary={!open && summary ? <span className="mono">{summary}</span> : undefined}
      open={open}
      onToggle={() => setOpen((v) => !v)}
      testId={`skill-catalog-${item.id}`}
    >
      <div className="reasoning-body-indent">
        {isIncomplete && (
          <div style={{ fontSize: 12, color: 'var(--text-muted)', marginBottom: 6 }}>
            {t('timeline.skill.catalogIncomplete')}
          </div>
        )}
        {entries.length > 0 ? (
          <ul style={{ margin: 0, paddingLeft: 16, fontSize: 13 }}>
            {entries.map((entry) => (
              <li key={entry.name} style={{ marginBottom: 4 }}>
                <code className="mono">{entry.name}</code>: {entry.description}
              </li>
            ))}
          </ul>
        ) : (
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            {t('timeline.skill.catalogCleared')}
          </div>
        )}
      </div>
    </DisclosureRow>
  );
}

/**
 * Confirmed inline `/name` chips rendered alongside user messages when backed by
 * a durable `skill-invocation` event in the same turn.
 */
export function UserInvokedSkillChips({
  skills,
}: {
  skills?: readonly string[];
}): React.JSX.Element | null {
  const { t } = useI18n();
  if (!skills || skills.length === 0) return null;
  return (
    <div
      className="user-invoked-skills"
      data-testid="user-invoked-skills"
      style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginTop: 4 }}
    >
      {skills.map((name) => (
        <span
          key={name}
          className="pill violet mono"
          title={t('timeline.skill.invokedBadge', { name })}
        >
          /{name}
        </span>
      ))}
    </div>
  );
}

/**
 * Derive a descriptive title and icon when a process group contains skill
 * invocation or catalog disclosures without tool calls.
 */
export function summarizeSkillProcessGroup(
  contexts: readonly TimelineContextItem[],
  t: (key: string, params?: Record<string, string | number>) => string,
): { title: string; icon: React.JSX.Element } | null {
  const invokedNames: string[] = [];
  for (const ctx of contexts) {
    if (ctx.producer !== 'skill-invocation') continue;
    const metaName = typeof ctx.metadata?.name === 'string' ? ctx.metadata.name : null;
    const name = metaName || parseFrozenSkillContent(ctx.text).name || 'skill';
    if (!invokedNames.includes(name)) invokedNames.push(name);
  }
  if (invokedNames.length > 0) {
    return {
      title: t('timeline.skill.invokedBadge', { name: invokedNames.join(', ') }),
      icon: <Sparkles size={14} />,
    };
  }
  const catalog = [...contexts].reverse().find((c) => c.producer === 'skill-catalog');
  if (!catalog) return null;
  const entries = readCatalogEntries(catalog.metadata);
  const isUpdate =
    Boolean(catalog.metadata?.update) || catalog.form === 'update' || catalog.form === 'tombstone';
  const title =
    entries.length === 0
      ? t('timeline.skill.catalogCleared')
      : isUpdate
        ? t('timeline.skill.catalogUpdated', { count: entries.length })
        : t('timeline.skill.catalogInitial', { count: entries.length });
  return { title, icon: <BookOpen size={14} /> };
}
