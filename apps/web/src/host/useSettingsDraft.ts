import { useEffect, useRef, useState } from 'react';

import { useI18n } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';
import { HttpError } from '@/services/httpBase';

import type { ConfigSnapshot } from '@/services/hostApiClient';
import type { I18nKey } from '@/i18n/localeRuntime';
import type { SetStateAction } from 'react';

type Config = Record<string, unknown>;
export type SaveSettings = (
  pluginId: string, config: Config, expectedRevision?: number, expectedPatchRevision?: number,
) => Promise<ConfigSnapshot | void>;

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
  patchRevision?: number, reload?: () => Promise<ConfigSnapshot>,
) {
  const { t } = useI18n();
  const [base, setBase] = useState({ value, revision, patchRevision });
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
    setBase((prev) => prev.revision == null || revision > prev.revision ? { value, revision, patchRevision } : prev);
  }, [dirty, revision, saving, value, verify, patchRevision]);

  const resetNotice = () => {
    setNotice(undefined);
    if (!verify) setError(undefined);
  };
  const setDraft = (next: SetStateAction<Config>) => {
    resetNotice();
    setEdits((prev) => typeof next === 'function' ? next(prev ?? base.value) : next);
  };
  const setRawJson = (next: string) => { resetNotice(); setJson(next); };
  const parse = (): Config | undefined => {
    if (raw && json !== undefined) {
      try {
        const parsed: unknown = JSON.parse(json);
        if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) return parsed as Config;
      } catch { /* The local JSON is editable. A malformed server response must be verified. */ }
      return undefined;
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
      if (!payload) return setError('settings.invalidJson');
      const result = await save(pluginId, payload, base.revision, base.patchRevision);
      // Never copy submitted (possibly secret) values into the saved snapshot.
      if (result) setBase({ value: result.config, revision: result.revision, patchRevision: result.patchRevision });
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
      const local = merge ? parse() : undefined;
      if (merge && !local) return setError('settings.invalidJson');
      const latest = await (reload ? reload() : hostApiClient.getPluginConfigVersioned(pluginId));
      if (latest.plugin_id !== pluginId || !Number.isSafeInteger(latest.revision) ||
          (base.patchRevision != null && latest.patchRevision == null)) throw new Error();
      const changed = local ? rebase(base.value, local, latest.config) : undefined;
      setBase({ value: latest.config, revision: latest.revision, patchRevision: latest.patchRevision });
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
    baseValue: base.value,
    draft: edits ?? (revision == null && base.revision == null ? value : base.value),
    rawJson: json ?? JSON.stringify(base.value, null, 2),
    setDraft, setRawJson, dirty, saving, verify, submit, reconcile,
    error: error ? t(error) : undefined,
    notice: notice ? t(notice) : undefined,
  };
}
