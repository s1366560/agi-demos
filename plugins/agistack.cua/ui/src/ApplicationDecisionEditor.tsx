import { useEffect, useState } from 'react';
import type { CuaApplicationDecision } from '@agistack/cua-contracts/generated/CuaApplicationDecision';
import type { CuaApplicationDecisionRequest } from '@agistack/cua-contracts/generated/CuaApplicationDecisionRequest';

type Props = {
  zh: boolean;
  checked?: number;
  busy: boolean;
  onDecision: (request: CuaApplicationDecisionRequest) => Promise<void>;
};

export function ApplicationDecisionEditor({ zh, busy, onDecision, checked }: Props) {
  const [id, setId] = useState('');
  const [error, setError] = useState<string | null>(null);
  useEffect(() => { setError(null); }, [checked]);
  const disabled = busy || !id.trim();

  const save = async (decision: CuaApplicationDecision) => {
    if (disabled) return;
    setError(null);
    try {
      await onDecision({ id: id.trim(), decision });
      setId('');
    } catch {
      setError(zh ? '尚未确认应用授权结果，请刷新列表后再决定。'
        : 'Application permission unconfirmed. Refresh the list before deciding again.');
    }
  };

  return (
    <div className="cua-decision-editor">
      <p className="cua-muted">
        {zh
          ? '从 cua.listApps() 复制完整的应用 ID。此决定适用于本机所有会话，直到你将其移除或更改。允许后，模型可读取并操作该应用。'
          : 'Copy the exact ID from cua.listApps(). Your decision applies to all sessions on this desktop until changed or removed. Allowing an app lets the model read and control it.'}
      </p>
      <div className="cua-decision-actions">
        <label>
          {zh ? '应用 ID' : 'Bundle ID'}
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
          {zh ? '始终允许' : 'Always allow'}
        </button>
        <button type="button" disabled={disabled} onClick={() => void save('always_deny')}>
          {zh ? '始终拒绝' : 'Always deny'}
        </button>
      </div>
      {error && <div role="alert" className="cua-error-banner">{error}</div>}
    </div>
  );
}
