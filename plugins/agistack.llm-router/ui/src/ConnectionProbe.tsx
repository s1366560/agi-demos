import { useState } from 'react';
import { Zap } from 'lucide-react';
import { useLlmSdk } from './provider';
import type { TestLlmRequest } from '@agistack/llm-router-contracts/generated/TestLlmRequest';
import type { TestLlmResponse } from '@agistack/llm-router-contracts/generated/TestLlmResponse';

export function ConnectionProbe({ draft, setField }: {
  draft: Record<string, unknown>;
  setField: (name: string, value: string) => void;
}) {
  const sdk = useLlmSdk();
  const [status, setStatus] = useState<string | null>(null);
  const [llmTesting, setLlmTesting] = useState(false);
  const [llmProbe, setLlmProbe] = useState<TestLlmResponse | null>(null);
  if (!sdk) return null;
  const handleTestLlm = async (llm: Record<string, unknown>): Promise<void> => {
    setLlmTesting(true);
    try {
      const req: TestLlmRequest = {
        provider: String(llm.provider ?? 'local'),
        base_url: llm.base_url ? String(llm.base_url) : null,
        model: llm.model ? String(llm.model) : null,
        api_key: llm.api_key ? String(llm.api_key) : null,
      };
      const res = await sdk.routes.fetch<TestLlmResponse>('/test', {
        method: 'POST',
        body: JSON.stringify(req),
      });
      setLlmProbe(res);
      setStatus(
        res.ok
          ? `LLM connection OK (${res.latency_ms}ms): ${res.message}`
          : `LLM probe failed: ${res.message}`,
      );
    } catch (err) {
      setStatus(`LLM probe error: ${String(err)}`);
    } finally {
      setLlmTesting(false);
    }
  };
  return (
    <>
      {status && <span className="pill neutral" role="status">{status}</span>}
      <button
        type="button"
        className="btn"
        disabled={llmTesting}
        onClick={() => void handleTestLlm(draft)}
      >
        <Zap size={14} />
        {llmTesting ? 'Probing...' : 'Test Connection'}
      </button>
      {llmProbe && (
        <div className="llm-probe-box" data-testid="llm-probe-result">
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
            <span className={llmProbe.ok ? 'pill ok' : 'pill err'}>
              {llmProbe.ok ? `OK · ${llmProbe.latency_ms}ms` : 'FAILED'}
            </span>
            <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
              {llmProbe.message}
            </span>
          </div>
          {llmProbe.available_models.length > 0 && (
            <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
              {llmProbe.available_models.slice(0, 12).map((m) => (
                <button
                  key={m}
                  type="button"
                  className="btn sm"
                  onClick={() => setField('model', m)}
                  title={`Select model ${m}`}
                >
                  {m}
                </button>
              ))}
            </div>
          )}
        </div>
      )}
    </>
  );
}
