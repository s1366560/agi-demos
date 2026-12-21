import { useEffect, useState } from 'react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import type { CuaApplicationDecision } from '@agistack/cua-contracts/generated/CuaApplicationDecision';
import type { CuaApplicationDecisionRequest } from '@agistack/cua-contracts/generated/CuaApplicationDecisionRequest';
import { translateCua } from './locale';
import type { CuaI18nKey } from './locale';

type Props = {
  locale: string;
  checked?: number;
  busy: boolean;
  onDecision: (request: CuaApplicationDecisionRequest) => Promise<void>;
};

export function ApplicationDecisionEditor({ locale, checked, busy, onDecision }: Props) {
  const { t } = useI18n();
  const zh = locale.startsWith('zh');
  const tr = (key: CuaI18nKey) => translateCua(key, locale, t);
  const [id, setId] = useState('');
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    setError(null);
  }, [checked]);
  const disabled = busy || !id.trim();

  const save = async (decision: CuaApplicationDecision) => {
    if (disabled) return;
    setError(null);
    try {
      await onDecision({ id: id.trim(), decision });
      setId('');
    } catch {
      setError(
        zh
          ? '尚未确认应用授权结果，请刷新列表后再决定。'
          : 'Application permission unconfirmed. Refresh the list before deciding again.',
      );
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
      {error && (
        <div role="alert" className="cua-error-banner">
          {error}
        </div>
      )}
    </div>
  );
}
