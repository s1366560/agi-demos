import { useEffect, useRef, useState } from 'react';

import { useI18n } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';
import { HttpError } from '@/services/httpBase';

import type { PluginConfigUpdateResponse } from '@/generated/PluginConfigUpdateResponse';
import type { I18nKey } from '@/i18n/localeRuntime';
import type { SetStateAction } from 'react';

type Config = Record<string, unknown>;
export type SaveSettings = (
  pluginId: string, config: Config, expectedRevision?: number,
) => Promise<PluginConfigUpdateResponse | void>;

// Keep only the fields edited since this form's original snapshot. A user
// explicitly requests this merge and must review it before a separate save.
function rebase(base: Config, edits: Config, current: Config): Config {
  const merged = new Map(Object.entries(current));
  for (const key of new Set([...Object.keys(base), ...Object.keys(edits)])) {
    if (JSON.stringify(base[key]) === JSON.stringify(edits[key])) continue;
    if (Object.hasOwn(edits, key)) merged.set(key, edits[key]);
    else merged.delete(key);
  }
  return Object.fromEntries(merged);
}

function failureKey(error: unknown): I18nKey {
  if (error instanceof SyntaxError) return 'settings.invalidJson';
  if (!(error instanceof HttpError)) return 'settings.checkSave';
  if (error.status === 401) return 'settings.unauthorized';
  if (error.status === 403) return 'settings.forbidden';
  if (error.status === 409) return 'settings.conflict';
  switch (error.failure?.code) {
    case 'CONFIG_RECOVERY_PENDING': return 'settings.checkSave';
    case 'CONFIG_VAULT_ERROR': return 'settings.vaultError';
    case 'CONFIG_INVALID': return 'settings.invalid';
    case 'CONFIG_SAVE_FAILED':
    case 'CONFIG_APPLY_FAILED': return 'settings.saveFailed';
    default: return 'settings.checkSave';
  }
}

/** Local editor state, deliberately never persisted to browser storage. */
export function useSettingsDraft(
  pluginId: string, value: Config, revision: number | undefined, raw: boolean, save: SaveSettings,
) {
  const { t } = useI18n();
  const [base, setBase] = useState({ value, revision });
  const [edits, setEdits] = useState<Config>();
  const [json, setJson] = useState<string>();
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<I18nKey>();
  const [error, setError] = useState<I18nKey>();
  const [verify, setVerify] = useState(false);
  const busy = useRef(false);
  const dirty = edits !== undefined || json !== undefined;

  useEffect(() => {
    if (dirty || saving || verify || revision == null) return;
    setBase((prev) => prev.revision == null || revision > prev.revision ? { value, revision } : prev);
  }, [dirty, revision, saving, value, verify]);

  const resetNotice = () => {
    setNotice(undefined);
    if (!verify) setError(undefined);
  };
  const setDraft = (next: SetStateAction<Config>) => {
    resetNotice();
    setEdits((prev) => typeof next === 'function' ? next(prev ?? base.value) : next);
  };
  const setRawJson = (next: string) => { resetNotice(); setJson(next); };
  const parse = (): Config => {
    if (raw && json !== undefined) {
      const parsed: unknown = JSON.parse(json);
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) throw new SyntaxError();
      return parsed as Config;
    }
    return edits ?? base.value;
  };

  const submit = async () => {
    if (busy.current || verify) return;
    busy.current = true;
    setSaving(true);
    resetNotice();
    try {
      const payload = parse();
      const result = await save(pluginId, payload, base.revision);
      // Never copy submitted (possibly secret) values into the saved snapshot.
      if (result) setBase({ value: result.config, revision: result.revision });
      setEdits(undefined);
      setJson(undefined);
      setNotice(result?.applied === false ? 'settings.pending' : 'common.saved');
    } catch (err) {
      const key = failureKey(err);
      setVerify(key === 'settings.conflict' || key === 'settings.checkSave');
      setError(key);
    } finally {
      busy.current = false;
      setSaving(false);
    }
  };

  const reconcile = async (merge: boolean) => {
    if (busy.current) return;
    busy.current = true;
    setSaving(true);
    try {
      const latest = await hostApiClient.getPluginConfigVersioned(pluginId);
      if (latest.plugin_id !== pluginId || !Number.isSafeInteger(latest.revision)) throw new Error();
      const changed = merge ? rebase(base.value, parse(), latest.config) : undefined;
      setBase({ value: latest.config, revision: latest.revision });
      setEdits(raw ? undefined : changed);
      setJson(raw && changed ? JSON.stringify(changed, null, 2) : undefined);
      setNotice(merge ? 'settings.review' : undefined);
      setVerify(false);
      setError(undefined);
    } catch (err) {
      setError(failureKey(err));
    } finally {
      busy.current = false;
      setSaving(false);
    }
  };

  return {
    draft: edits ?? (revision == null && base.revision == null ? value : base.value),
    rawJson: json ?? JSON.stringify(base.value, null, 2),
    setDraft, setRawJson, saving, verify, submit, reconcile,
    error: error ? t(error) : undefined,
    notice: notice ? t(notice) : undefined,
  };
}
