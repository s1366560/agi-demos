import { useState } from 'react';
import type { PluginSettingsActionProps } from '@agistack/plugin-ui-sdk';
import type { TestLlmResponse } from '@agistack/llm-router-contracts/generated/TestLlmResponse';

export function LlmRouterSettingsAction({ sdk, value }: PluginSettingsActionProps): React.JSX.Element {
  const [probing, setProbing] = useState(false);
  const [result, setResult] = useState<string | null>(null);

  const handleTest = async (): Promise<void> => {
    setProbing(true);
    setResult(null);
    try {
      const res = await sdk.routes.fetch<TestLlmResponse>(
        '/test',
        {
          method: 'POST',
          body: JSON.stringify({
            provider: String(value.provider ?? 'local'),
            model: String(value.model ?? ''),
            base_url: value.base_url ? String(value.base_url) : null,
            api_key: value.api_key ? String(value.api_key) : null,
          }),
        },
      );
      setResult(`${res.ok ? 'OK' : 'ERR'} (${res.latency_ms}ms): ${res.message}`);
    } catch (err) {
      setResult(`Error: ${String(err)}`);
    } finally {
      setProbing(false);
    }
  };

  return (
    <>
      <button
        type="button"
        className="btn ghost sm"
        disabled={probing}
        onClick={() => void handleTest()}
      >
        {probing ? 'Testing...' : 'Test Connection'}
      </button>
      {result && (
        <span className="pill mono" style={{ fontSize: 11 }}>
          {result}
        </span>
      )}
    </>
  );
}
