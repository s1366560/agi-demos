import React, { useState } from 'react';
import { ChevronDown, ChevronRight, Lock, Minus, Plus } from 'lucide-react';

import { useI18n } from '@/i18n/localeRuntime';
import {
  themeRuntime,
  useTheme,
  type CollapseTiming,
  type ThemePreference,
  type TimelineDensity,
} from '@/theme/themeRuntime';

export function GeneralSettingsPane(): React.JSX.Element {
  const { locale, setLocale, locales, t } = useI18n();
  const {
    preference,
    fontSizes,
    timelineDensity,
    autoCollapseTurns,
    collapseTiming,
    foldedReplies,
  } = useTheme();
  const [showExtraFonts, setShowExtraFonts] = useState(false);

  const appearanceCards: { id: ThemePreference; label: string }[] = [
    { id: 'light', label: t('settings.appearance.light') },
    { id: 'dark', label: t('settings.appearance.dark') },
    { id: 'system', label: t('settings.appearance.system') },
  ];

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
    <div className="general-settings-pane" data-testid="general-settings-pane">
      {/* Preferences Group */}
      <section className="settings-group">
        <h3 className="settings-group-title">{t('settings.group.preferences')}</h3>
        <div className="settings-card">
          {/* Language row */}
          <div className="settings-row">
            <div className="settings-row-info">
              <span className="settings-row-label">{t('settings.language.label')}</span>
              <span className="settings-row-desc">{t('settings.language.desc')}</span>
            </div>
            <select
              aria-label={t('settings.language.label')}
              className="select-input"
              style={{ minWidth: 160 }}
              value={locale}
              onChange={(e) => setLocale(e.target.value)}
              data-testid="settings-locale-select"
            >
              {locales.map((opt) => (
                <option key={opt.id} value={opt.id}>
                  {opt.label}
                </option>
              ))}
            </select>
          </div>

          {/* Appearance row */}
          <div className="settings-row vertical">
            <div className="settings-row-info">
              <span className="settings-row-label">{t('settings.appearance.label')}</span>
              <span className="settings-row-desc">{t('settings.appearance.desc')}</span>
            </div>
            <div
              className="appearance-grid"
              role="radiogroup"
              aria-label={t('settings.appearance.label')}
            >
              {appearanceCards.map((card) => {
                const selected = preference === card.id;
                return (
                  <button
                    key={card.id}
                    type="button"
                    role="radio"
                    aria-checked={selected}
                    className={`appearance-card ${selected ? 'active' : ''}`}
                    onClick={() => themeRuntime.setPreference(card.id)}
                    data-testid={`theme-card-${card.id}`}
                  >
                    <div className={`appearance-preview preview-${card.id}`} aria-hidden="true">
                      <span className="preview-sidebar" />
                      <span className="preview-canvas">
                        <span className="preview-line short" />
                        <span className="preview-line long" />
                      </span>
                    </div>
                    <span className="appearance-label">{card.label}</span>
                  </button>
                );
              })}
            </div>
          </div>

          {/* Typography row */}
          <div className="settings-row vertical">
            <div className="settings-row-inline-top">
              <div className="settings-row-info">
                <span className="settings-row-label">{t('settings.typography.textSize')}</span>
              </div>
              <div className="font-stepper">
                <button
                  type="button"
                  className="btn ghost icon-only"
                  aria-label="Decrease text size"
                  onClick={() => themeRuntime.setFontSize('text', fontSizes.text - 1)}
                >
                  <Minus size={12} />
                </button>
                <span className="mono font-stepper-val">{fontSizes.text}px</span>
                <button
                  type="button"
                  className="btn ghost icon-only"
                  aria-label="Increase text size"
                  onClick={() => themeRuntime.setFontSize('text', fontSizes.text + 1)}
                >
                  <Plus size={12} />
                </button>
              </div>
            </div>

            <button
              type="button"
              className="settings-disclosure-btn"
              onClick={() => setShowExtraFonts((v) => !v)}
              aria-expanded={showExtraFonts}
            >
              {showExtraFonts ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
              <span>{t('settings.typography.more')}</span>
            </button>

            {showExtraFonts && (
              <div className="settings-sub-rows">
                <div className="settings-sub-row">
                  <span>{t('settings.typography.codeSize')}</span>
                  <div className="font-stepper">
                    <button
                      type="button"
                      className="btn ghost icon-only"
                      aria-label="Decrease code size"
                      onClick={() => themeRuntime.setFontSize('code', fontSizes.code - 0.5)}
                    >
                      <Minus size={12} />
                    </button>
                    <span className="mono font-stepper-val">{fontSizes.code}px</span>
                    <button
                      type="button"
                      className="btn ghost icon-only"
                      aria-label="Increase code size"
                      onClick={() => themeRuntime.setFontSize('code', fontSizes.code + 0.5)}
                    >
                      <Plus size={12} />
                    </button>
                  </div>
                </div>
                <div className="settings-sub-row">
                  <span>{t('settings.typography.terminalSize')}</span>
                  <div className="font-stepper">
                    <button
                      type="button"
                      className="btn ghost icon-only"
                      aria-label="Decrease terminal size"
                      onClick={() => themeRuntime.setFontSize('terminal', fontSizes.terminal - 0.5)}
                    >
                      <Minus size={12} />
                    </button>
                    <span className="mono font-stepper-val">{fontSizes.terminal}px</span>
                    <button
                      type="button"
                      className="btn ghost icon-only"
                      aria-label="Increase terminal size"
                      onClick={() => themeRuntime.setFontSize('terminal', fontSizes.terminal + 0.5)}
                    >
                      <Plus size={12} />
                    </button>
                  </div>
                </div>
              </div>
            )}
          </div>
        </div>
      </section>

      {/* Chat & Timeline Group */}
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
                  onClick={() => themeRuntime.setTimelineDensity(d.id)}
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
                  onChange={(e) => themeRuntime.setCollapseTiming(e.target.value as CollapseTiming)}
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
                  onChange={(e) => themeRuntime.setAutoCollapseTurns(e.target.checked)}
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
                  onClick={() => themeRuntime.setFoldedReplies(opt.id)}
                >
                  {opt.label}
                </button>
              ))}
            </div>
          </div>
        </div>
      </section>

      {/* Shortcuts & Vault Group */}
      <section className="settings-group">
        <h3 className="settings-group-title">{t('settings.group.shortcuts')}</h3>
        <div className="settings-card">
          <div className="settings-row">
            <span className="settings-row-label">{t('settings.shortcuts.rightSidebar')}</span>
            <kbd className="kbd-pill">Cmd/Ctrl + Alt + B</kbd>
          </div>
          <div className="settings-row">
            <span className="settings-row-label">{t('settings.shortcuts.commandPalette')}</span>
            <kbd className="kbd-pill">Cmd/Ctrl + K</kbd>
          </div>
          <div className="settings-row">
            <span className="settings-row-label">{t('settings.shortcuts.openSettings')}</span>
            <kbd className="kbd-pill">Cmd/Ctrl + ,</kbd>
          </div>
          <div className="settings-row">
            <span className="settings-row-label">{t('settings.shortcuts.vault')}</span>
            <span
              className="pill ok"
              style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}
            >
              <Lock size={11} />
              {t('settings.shortcuts.vaultBadge')}
            </span>
          </div>
        </div>
      </section>
    </div>
  );
}
