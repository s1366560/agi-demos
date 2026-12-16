import { useI18n } from '@agistack/plugin-ui-sdk';
import { useTimelinePreferences, timelinePreferences, type TimelineDensity, type CollapseTiming } from './preferences';

export function TimelineSettings() {
  const { t } = useI18n();
  const { timelineDensity, collapseTiming, autoCollapseTurns, foldedReplies } = useTimelinePreferences();

  const densities: { id: TimelineDensity; label: string }[] = [
    { id: 'compact', label: t('settings.timeline.compact') },
    { id: 'standard', label: t('settings.timeline.standard') },
    { id: 'detailed', label: t('settings.timeline.detailed') },
    { id: 'verbose', label: t('settings.timeline.verbose') },
  ];

  const foldedReplyOptions: { id: 'all' | 'final'; label: string }[] = [
    { id: 'all', label: t('settings.timeline.foldedAll') },
    { id: 'final', label: t('settings.timeline.foldedFinal') },
  ];

  return (
    <section className="settings-group">
      <h3 className="settings-group-title">{t('settings.group.timeline')}</h3>
      <div className="settings-card">
        <div className="settings-row vertical">
          <div className="settings-row-info">
            <span className="settings-row-label">{t('settings.timeline.densityLabel')}</span>
            <span className="settings-row-desc">{t('settings.timeline.densityDesc')}</span>
          </div>
          <div
            className="segmented-control"
            role="radiogroup"
            aria-label={t('settings.timeline.densityLabel')}
          >
            {densities.map((d) => (
              <button
                key={d.id}
                type="button"
                role="radio"
                aria-checked={timelineDensity === d.id}
                className={timelineDensity === d.id ? 'active' : ''}
                onClick={() => timelinePreferences.setTimelineDensity(d.id)}
              >
                {d.label}
              </button>
            ))}
          </div>
        </div>

        <div className="settings-row">
          <div className="settings-row-info">
            <span className="settings-row-label">{t('settings.timeline.autoCollapseLabel')}</span>
            <span className="settings-row-desc">{t('settings.timeline.autoCollapseDesc')}</span>
          </div>
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 10 }}>
            {autoCollapseTurns && (
              <select
                aria-label="Auto-collapse timing"
                className="select-input compact-select"
                value={collapseTiming}
                onChange={(e) => timelinePreferences.setCollapseTiming(e.target.value as CollapseTiming)}
              >
                <option value="on_completion">{t('settings.timeline.onCompletion')}</option>
                <option value="on_next_input">{t('settings.timeline.onNextInput')}</option>
              </select>
            )}
            <label className="toggle-switch">
              <input
                type="checkbox"
                aria-label={t('settings.timeline.autoCollapseLabel')}
                checked={autoCollapseTurns}
                onChange={(e) => timelinePreferences.setAutoCollapseTurns(e.target.checked)}
              />
              <span className="toggle-track" aria-hidden="true">
                <span className="toggle-thumb" />
              </span>
            </label>
          </div>
        </div>

        <div className="settings-row vertical">
          <div className="settings-row-info">
            <span className="settings-row-label">{t('settings.timeline.foldedRepliesLabel')}</span>
            <span className="settings-row-desc">{t('settings.timeline.foldedRepliesDesc')}</span>
          </div>
          <div
            className="segmented-control"
            role="radiogroup"
            aria-label={t('settings.timeline.foldedRepliesLabel')}
            data-testid="settings-folded-replies"
          >
            {foldedReplyOptions.map((opt) => (
              <button
                key={opt.id}
                type="button"
                role="radio"
                aria-checked={foldedReplies === opt.id}
                className={foldedReplies === opt.id ? 'active' : ''}
                onClick={() => timelinePreferences.setFoldedReplies(opt.id)}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>
      </div>
    </section>
  );
}

export { AgentSettings } from '../AgentSettings';
