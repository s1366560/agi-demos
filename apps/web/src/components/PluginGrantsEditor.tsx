import { usePanel } from '@/host/notifications/panels';
import { useLayoutEffect, useRef, useState } from 'react';
import { Save } from 'lucide-react';
import { useI18n } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';
import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';
import type { PluginInstalledTabProps } from './PluginInstalledTab';

export function PluginGrantsEditor({ plugin, revision, onSave, close }: {
  plugin: InstalledPluginDto;
  revision: number;
  onSave: PluginInstalledTabProps['onUpdatePermissions'];
  close: () => void;
}) {
  const { t } = useI18n();
  // Background task polling must never advance the base of an open authorization draft.
  const [base, setBase] = useState({grants: plugin.permissions_granted, revision});
  const [draft, setDraft] = useState(base.grants);
  const [custom, setCustom] = useState('');
  const [busy, setBusy] = useState(false);
  const panel = usePanel('plugins:installed',false);
  const issue = 'grants:' + plugin.id;
  const [verify, setVerify] = useState(false);
  const verifying = useRef(false);
  const mounted = useRef(false);
  // While open, only the editor can merge this draft. On dismissal retain
  // just the target and a safe label, never the changed permissions.
  useLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      if (verifying.current) panel.report(issue,'notice.checkChange',plugin.name);
    };
  },[panel,issue,plugin.name]);
  const [review, setReview] = useState(false);
  const removed = base.grants.filter(p => !draft.includes(p));
  const added = draft.filter(p => !base.grants.includes(p));
  const known = [...new Set([...plugin.permissions_required, ...(plugin.permissions_optional ?? []), ...base.grants, ...draft])];

  async function save() {
    if (verify || busy) return;
    setBusy(true);
    try {
      await onSave(plugin.id, draft, base.revision);
      verifying.current = false;
      panel.resolve(issue);
      if (mounted.current) close();
    } catch {
      verifying.current = true;
      if (!mounted.current) panel.report(issue,'notice.checkChange',plugin.name);
      setVerify(true);
      setReview(false);
    } finally { setBusy(false); }
  }

  async function reload(merge: boolean) {
    setBusy(true);
    try {
      const next = await hostApiClient.getPluginsOverview();
      const grants = next.plugins.find(p => p.id === plugin.id)?.permissions_granted;
      if (!mounted.current || !grants || next.patchRevision == null) return;
      setBase({grants, revision:next.patchRevision});
      setDraft(merge ? [...new Set([...grants.filter(p => !removed.includes(p)), ...added])] : grants);
      verifying.current = false;
      panel.resolve(issue);
      setVerify(false);
      setReview(merge);
      setCustom('');
    } catch { setVerify(true); }
    finally { setBusy(false); }
  }

  return <fieldset className="plugin-grants" disabled={busy} data-testid={'perms-editor-' + plugin.id}>
    <legend>{t('settings.permissions')}</legend>
    <div className="plugin-summary">
      {known.map(p => <label className="mono" key={p}>
        <input type="checkbox" checked={draft.includes(p)}
          onChange={() => setDraft(draft.includes(p) ? draft.filter(grant => grant !== p) : [...draft, p])} />
        {p === 'ui:notify' ? t('notice.grant') : p}
      </label>)}
    </div>
    <div className="plugin-summary">
      <input aria-label={t('plugin.installedTab.addGrant', { id: plugin.id })} className="text-input mono"
        placeholder="events.publish:custom.*" value={custom} onChange={e => setCustom(e.target.value)} />
      <button type="button" className="btn ghost sm" disabled={!custom.trim()} onClick={() => {
        if (!draft.includes(custom.trim())) setDraft([...draft, custom.trim()]);
        setCustom('');
      }}>{t('plugin.add')}</button>
    </div>
    {!!removed.length && <span>{t('plugin.revoking')} {removed.join(', ')}</span>}
    {verify && <div className="host-issue" role="alert">
      <p>{t('settings.checkSave')}</p>
      <button className="btn sm" onClick={() => void reload(true)}>{t('settings.merge')}</button>
      <button className="btn sm" onClick={() => void reload(false)}>{t('settings.discard')}</button>
    </div>}
    {review && <p>{t('settings.review')}</p>}
    <div className="plugin-summary">
      <button type="button" className="btn primary sm" disabled={verify || !!custom.trim()} onClick={() => void save()}>
        <Save size={12} />{t('plugin.savePermissions')}
      </button>
      <button className="btn ghost sm" onClick={close}>{t('common.cancel')}</button>
    </div>
  </fieldset>;
}
