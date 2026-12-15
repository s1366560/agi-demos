import { useCallback, useEffect, useRef, useState } from 'react';

import type { LlmNetworkCheck } from '@agistack/llm-router-contracts/generated/LlmNetworkCheck';
import type { LlmNetworkPolicyDto } from '@agistack/llm-router-contracts/generated/LlmNetworkPolicyDto';
import type { LlmNetworkResultDto } from '@agistack/llm-router-contracts/generated/LlmNetworkResultDto';
import type { LlmNetworkUpdate } from '@agistack/llm-router-contracts/generated/LlmNetworkUpdate';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

type Operation = 'load' | 'save' | 'dns' | 'probe';
type Failure = 'load' | 'save' | 'conflict' | 'forbidden' | 'check' | 'ineligible' | 'limited' | 'timeout';

function failureFor(op: Operation, err: unknown): Failure {
  const status = err && typeof err === 'object' && 'status' in err ? err.status : undefined;
  if (status === 401 || status === 403) return 'forbidden';
  if (status === 409) return 'conflict';
  if (status === 422) return 'ineligible';
  if (status === 429) return 'limited';
  if (op === 'load' || op === 'save') return op;
  return status === 504 ? 'timeout' : 'check';
}

function initialSelection(policy: LlmNetworkPolicyDto, provider?: string) {
  if (!policy.can_manage) return '';
  const choices = policy.endpoints.filter((e) => e.available);
  // A recovery link with no concrete provider must never silently pick another
  // endpoint. Only a normal settings visit defaults to the active provider.
  if (provider !== undefined) {
    const matches = choices.filter((e) => e.provider === provider);
    return matches.length === 1 ? matches[0].id : '';
  }
  return choices.find((e) => e.active)?.id ?? (choices.length === 1 ? choices[0].id : '');
}

export function useNetworkPolicy(sdk: PluginUiSdk, provider?: string) {
  const [policy, setPolicy] = useState<LlmNetworkPolicyDto>();
  const [selected, setSelected] = useState('');
  const [result, setResult] = useState<LlmNetworkResultDto>();
  const [pending, setPending] = useState<Operation | null>('load');
  const [failure, setFailure] = useState<Failure>();
  const [saved, setSaved] = useState<'enabled' | 'revoked'>();
  const [changed, setChanged] = useState(false);
  const [confirmed, setConfirmed] = useState(false);
  const inflight = useRef<AbortController>(undefined);

  const endpoint = policy?.can_manage ? policy.endpoints.find((e) => e.id === selected) : undefined;
  const saving = pending === 'save';
  const canRevoke = endpoint?.enabled && endpoint.source === 'settings';
  const canGrant =
    !endpoint?.enabled &&
    endpoint?.available &&
    !policy?.managed &&
    endpoint.scheme === 'https' &&
    endpoint.port === 443 &&
    endpoint.source === 'default' &&
    result?.status === 'synthetic_blocked';
  const editable = !saving && (canRevoke || (!pending && canGrant));

  const resetDraft = useCallback(() => {
    setChanged(false);
    setConfirmed(false);
  }, []);

  const select = useCallback(
    (id: string) => {
      inflight.current?.abort();
      setSelected(id);
      setResult(undefined);
      setSaved(undefined);
      setFailure(undefined);
      setPending(null);
      resetDraft();
    },
    [resetDraft],
  );

  const request = useCallback(
    async (op: Operation, send: (signal: AbortSignal) => Promise<void>) => {
      inflight.current?.abort();
      const controller = new AbortController();
      inflight.current = controller;
      setFailure(undefined);
      setPending(op);
      try {
        await send(controller.signal);
      } catch (err) {
        if (controller.signal.aborted) return;
        // Never expose raw error bodies or blindly repeat a write that may have succeeded.
        const reason = failureFor(op, err);
        setFailure(reason);
        if (op === 'save' || op === 'load' || reason === 'forbidden' || reason === 'conflict') {
          setPolicy(undefined);
          resetDraft();
        }
      } finally {
        if (!controller.signal.aborted) setPending(null);
      }
    },
    [resetDraft],
  );

  const load = useCallback(
    () =>
      request('load', async (signal) => {
        const next = await sdk.routes.fetch<LlmNetworkPolicyDto>('/network-policy', {
          cache: 'no-store',
          signal,
        });
        if (signal.aborted) return;
        setPolicy(next);
        setSelected(initialSelection(next, provider));
        setResult(undefined);
        setSaved(undefined);
        resetDraft();
      }),
    [request, sdk, provider, resetDraft],
  );

  useEffect(() => {
    void load();
    return () => inflight.current?.abort();
  }, [load]);

  const check = useCallback(
    (kind: 'dns' | 'probe') => {
      if (!endpoint?.available || !policy) return;
      setResult(undefined);
      void request(kind, async (signal) => {
        const payload: LlmNetworkCheck = { endpoint_id: endpoint.id, kind };
        const next = await sdk.routes.fetch<LlmNetworkResultDto>('/network-policy/check', {
          method: 'POST',
          body: JSON.stringify(payload),
          signal,
        });
        if (signal.aborted) return;
        if (next.endpoint_id !== endpoint.id || next.revision !== policy.revision) {
          setFailure('conflict');
          setPolicy(undefined);
          resetDraft();
          return;
        }
        setResult(next);
      });
    },
    [endpoint, policy, request, resetDraft, sdk],
  );

  useEffect(() => {
    check('dns');
  }, [check]);

  const save = () => {
    if (!policy || !endpoint || !editable || !changed || (!endpoint.enabled && !confirmed)) return;
    const payload: LlmNetworkUpdate = {
      endpoint_id: endpoint.id,
      revision: policy.revision,
      enabled: !endpoint.enabled,
      confirmed: !endpoint.enabled && confirmed,
    };
    void request('save', async (signal) => {
      const next = await sdk.routes.fetch<LlmNetworkPolicyDto>('/network-policy', {
        method: 'PUT',
        body: JSON.stringify(payload),
        signal,
      });
      if (signal.aborted) return;
      resetDraft();
      setResult(undefined);
      setSaved(payload.enabled ? 'enabled' : 'revoked');
      setPolicy(next);
      setSelected(next.endpoints.find((e) => e.id === endpoint.id)?.id ?? '');
    });
  };

  const toggle = () => {
    if (!editable) return;
    setSaved(undefined);
    setChanged(!changed);
    setConfirmed(false);
  };

  return {
    policy,
    endpoint,
    result,
    pending,
    failure,
    saved,
    changed,
    confirmed,
    editable,
    saving,
    select,
    toggle,
    setConfirmed,
    resetDraft,
    check,
    save,
    load,
  };
}
