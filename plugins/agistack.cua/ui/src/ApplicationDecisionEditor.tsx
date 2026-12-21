import { useState } from 'react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import type { CuaApplicationDecision } from '@agistack/cua-contracts/generated/CuaApplicationDecision';
import type { CuaApplicationDecisionRequest } from '@agistack/cua-contracts/generated/CuaApplicationDecisionRequest';
import { translateCua, type CuaI18nKey } from './locale';

type Props = {
  locale: string;
  busy: boolean;
  onDecision: (request: CuaApplicationDecisionRequest) => Promise<void>;
};

export function ApplicationDecisionEditor({ locale, busy, onDecision }: Props) {
  const { t } = useI18n();
  const tr = (key: CuaI18nKey) => translateCua(key, locale, t);
  const [id, setId] = useState('');
  const [error, setError] = useState<string | null>(null);
  const disabled = busy || !id.trim();

  const save = async (decision: CuaApplicationDecision) => {
    if (disabled) return;
    setError(null);
    try {
      await onDecision({ id: id.trim(), decision });
      setId('');
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  return (
    <div className="cua-decision-editor">
      <p className="cua-muted">{tr('cua.decisionHint')}</p>
      <div className="cua-decision-actions">
        <label>
          {tr('cua.bundleIdLabel')}
          <input
            type="text"
            autoComplete="off"
            autoCapitalize="off"
            spellCheck={false}
            placeholder="com.example.Editor"
            value={id}
            disabled={busy}
            onChange={(event) => {
              setId(event.target.value);
              setError(null);
            }}
          />
        </label>
        <button type="button" disabled={disabled} onClick={() => void save('always_allow')}>
          {tr('cua.alwaysAllow')}
        </button>
        <button type="button" disabled={disabled} onClick={() => void save('always_deny')}>
          {tr('cua.alwaysDeny')}
        </button>
      </div>
      {error && <div role="alert" className="cua-error-banner">{error}</div>}
    </div>
  );
}
