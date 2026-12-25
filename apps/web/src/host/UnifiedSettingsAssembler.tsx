import { Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  clientPluginRegistry, createPluginUiSdk, disposePluginUiSdk, forSettingsEditor,
  type HostViewContext, type PluginSettingsViewProps, type PluginUiSdk,
} from '@/host/PluginUiSdk';
import { settingsModuleUrl } from './settings/catalog';
import { PluginSdkProvider, type PluginSettingsViewComponent } from '@agistack/plugin-ui-sdk';
import { IncompatibleUi } from './clientBootGraph';
import { useClientModule } from './useClientModule';
import { usePackageBindings } from '@/plugins/packages/composition';
import { SandboxIframeHost } from '@/host/SandboxIframeHost';
import { SchemaSettingsRenderer } from '@/host/SchemaSettingsRenderer';
import { usePanel } from './notifications/panels';
import { useI18n } from '@/i18n/localeRuntime';
import { HttpError } from '@/services/httpBase';
import { hostApiClient, type ConfigSnapshot } from '@/services/hostApiClient';
import { SlotEntryBoundary } from '@/slots/SlotRegistry';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';

export interface UnifiedSettingsAssemblerProps extends
  Pick<PluginSettingsViewProps, 'initialTarget' | 'onClose' | 'canManageConfig'> {
  registerCloseGuard?: (guard: () => boolean | string) => () => void;
  section: UiAssemblySettingsSectionDto;
  principal: PrincipalDto | null;
  makeSdk?: (id: string) => PluginUiSdk;
  inactive?: boolean;
  onNavigateView: (viewId: string) => void;
  onNotify: (message: string) => void;
  onRefreshAssembly: () => Promise<void>;
}

function settingsPageLease(section: UiAssemblySettingsSectionDto, pages?: ReadonlyMap<string, UiLeaseDto>) {
  if (!settingsModuleUrl(section)) return undefined;
  const page = pages?.get(section.plugin_id);
  const entry = section.settings_view?.entry?.replace(/^\/+/, '');
  if (!page || !entry) return undefined;
  return page.entry.split('?', 1)[0].endsWith('/' + entry) ? page : undefined;
}

/** A single editor owns one versioned instance. Changing its identity destroys its draft. */
export function UnifiedSettingsAssembler(props: UnifiedSettingsAssemblerProps) {
  const { principal: p, section: s, canManageConfig, inactive } = props;
  const page = settingsPageLease(s, usePackageBindings().pages);
  const key = JSON.stringify([p?.tenant_id, p?.project_id, p?.user_id, s.plugin_id,
    p?.role, p?.permissions.slice().sort(), s.settings_view?.id, page?.entry ?? s.settings_module_url,
    page?.entry ?? s.settings_asset_url, inactive, canManageConfig]);
  return <Editor key={key} {...props} />;
}

function Editor(props: UnifiedSettingsAssemblerProps) {
  const { section, canManageConfig, registerCloseGuard, initialTarget, inactive, onClose, makeSdk } = props;
  const id = section.plugin_id;
  const panel = usePanel(`config:${id}`, !inactive);
  const issues = inactive ? undefined : panel;
  const { t } = useI18n();
  const view = section.settings_view;
  const {pages} = usePackageBindings();
  const page = settingsPageLease(section, pages);
  const moduleUrl = inactive ? undefined : page?.entry ?? settingsModuleUrl(section);
  const loaded = useClientModule(id, moduleUrl, view?.id, undefined, 'settings', page?.generation, page);
  const latest = useRef(props);
  latest.current = props;
  const refresh = () => {
    void Promise.resolve().then(() => latest.current.onRefreshAssembly())
      .catch(() => latest.current.onNotify(t('settings.refreshFailed')));
  };
  // Inactive instances never execute plugin code. Embedded editors own their fallback SDK.
  const shared = !inactive && makeSdk && (page || !pages?.has(id)) ? makeSdk(id) : undefined;
  const sdk = useMemo(() => inactive ? null : shared ? forSettingsEditor(shared) : createPluginUiSdk(id, {
    getPrincipal: () => latest.current.principal,
    navigate: view => latest.current.onNavigateView(view),
    notify: message => latest.current.onNotify(message),
    onSettingsUpdated: refresh,
  }), [inactive, shared, id]);
  useEffect(() => {
    if (!moduleUrl) return;
    if (loaded?.error) issues?.report('module','notice.configRead');
    else if (loaded?.component) issues?.resolve('module');
  },[moduleUrl,loaded?.component,loaded?.error,issues]);
  const [snapshot, setSnapshot] = useState<ConfigSnapshot>();
  const [failed, setFailed] = useState(false);
  const [attempt, retry] = useState(0);
  const needsRead = canManageConfig && !!section.schema && (moduleUrl != null || !section.settings_asset_url);
  const writing = useRef(false);
  const current = useRef(false);
  const reportIssue = useCallback<NonNullable<PluginSettingsViewProps['reportIssue']>>((kind, active) => {
    if (!current.current || !issues || (kind !== 'read' && kind !== 'write')) return;
    const key = 'editor:' + kind;
    if (!active) issues.resolve(key);
    else issues.report(key, kind === 'read' ? 'notice.configRead' : 'notice.checkChange');
  }, [issues]);
  useLayoutEffect(() => {
    current.current = true;
    return () => {
      current.current = false;
      if (!shared && sdk) queueMicrotask(() => {
        if (!current.current) disposePluginUiSdk(sdk);
      });
    };
  }, [shared, sdk]);
  useEffect(() => registerCloseGuard?.(() => !writing.current), [registerCloseGuard]);

  useEffect(() => {
    if (!needsRead) return;
    const controller = new AbortController();
    void hostApiClient.getPluginConfigVersioned(id, controller.signal).then(result => {
      if (result.patchRevision == null) throw new Error('Missing profile revision');
      if (controller.signal.aborted) return;
      setSnapshot(result);
      issues?.resolve('read');
      issues?.resolve('write');
    }).catch(() => {
      if (controller.signal.aborted) return;
      setFailed(true);
      issues?.report('read','notice.configRead');
    });
    return () => controller.abort();
  }, [id, needsRead, attempt, issues]);

  const invalidateOnDenial = (error: unknown) => {
    if (current.current && error instanceof HttpError && [401, 403, 404].includes(error.status)) {
      // Drop the entire editor, including any unsaved credentials, before refreshing access.
      setSnapshot(undefined);
      setFailed(true);
      refresh();
    }
  };
  const reload = async () => {
    try {
      const result = await hostApiClient.getPluginConfigVersioned(id);
      if (!current.current || result.patchRevision == null) throw new Error(t('settings.unavailable'));
      setSnapshot(result);
      issues?.resolve('write');
      return result;
    } catch (error) {
      if (current.current) issues?.report('write', error instanceof HttpError && error.status === 409
        ? 'settings.conflict' : 'notice.checkChange');
      invalidateOnDenial(error);
      throw error;
    }
  };

  async function save(plugin: string, config: Record<string, unknown>, revision?: number,
    profile?: number, partial = false) {
    if (!current.current || writing.current || !canManageConfig || id !== plugin ||
        revision == null || profile == null) throw new Error(t('settings.unavailable'));
    writing.current = true;
    try {
      const versions = { expected_revision: revision, expected_patch_revision: profile };
      const result = partial
        ? await hostApiClient.patchPluginConfig(id, { changes: config, ...versions })
        : await hostApiClient.updatePluginConfig(id, { config, ...versions });
      if (current.current) {
        setSnapshot(result);
        issues?.resolve('write');
        refresh();
      }
      return result;
    } catch (error) {
      if (current.current) issues?.report('write', error instanceof HttpError && error.status === 409
        ? 'settings.conflict' : 'notice.checkChange');
      invalidateOnDenial(error);
      throw error;
    } finally { writing.current = false; }
  }

  const status = (text: string) => <div className="card" role="status">{text}</div>;
  if (failed) return <div className="card" role="alert">
    {t('settings.unavailable')} <button className="btn sm" onClick={() => {
      setFailed(false); retry(n => n + 1);
    }}>{t('common.refresh')}</button>
  </div>;
  if (needsRead && !snapshot) return status(t('common.loading'));

  const viewId = id + ':' + view?.id;
  const Component = moduleUrl ? loaded?.component as PluginSettingsViewComponent | undefined
    : !view?.entry && !section.settings_asset_url && view?.renderer === 'client_module' && clientPluginRegistry.getSettingsView(viewId);
  const Action = !inactive && clientPluginRegistry.getSettingsAction(id);
  const value = snapshot?.config ?? section.value;
  const revision = snapshot?.revision ?? section.revision;

  // An unversioned View export uses the legacy host callbacks as well as its scoped SDK.
  const legacy = moduleUrl && loaded?.exports && !('agistackUi' in loaded.exports) ? {
    config: loaded.config,
    host: {
      principal: props.principal,
      sidebarOpen: false,
      rightbarOpen: false,
      onToggleSidebar: () => {},
      onToggleRightbar: () => {},
      onOpenFile: () => {},
      onOpenChanges: () => {},
      onOpenSettings: () => {},
      onOpenCommandPalette: () => {},
      onNavigateView: props.onNavigateView,
      onNotify: sdk?.ui.notify ?? (() => {}),
      onAssemblyChanged: props.onRefreshAssembly,
      onCloseView: onClose,
    } satisfies HostViewContext,
  } : {};

  function content() {
    if (moduleUrl && loaded?.error instanceof IncompatibleUi) return <div role="status">
      {t('notice.pluginPaused')} <button className="btn sm" onClick={() => props.onNavigateView('host:plugins')}>{t('notice.updatePlugin')}</button>
    </div>;
    if (moduleUrl && loaded?.error) return <div role="alert">
      {t('settings.unavailable')} <button className="btn sm" onClick={loaded.retry}>{t('auth.retry')}</button>
    </div>;
    if (moduleUrl && !Component) return status(t('common.loading'));
    if (sdk && Component) return <PluginSdkProvider sdk={sdk}><div data-plugin={id} style={{display:'contents'}}>
      <Component {...legacy}
      sdk={sdk} reportIssue={reportIssue} initialTarget={initialTarget?.viewId === viewId ? initialTarget : undefined}
      section={{ ...section, value, revision }} onClose={onClose} registerCloseGuard={registerCloseGuard}
      canManageConfig={canManageConfig} onRefreshAssembly={props.onRefreshAssembly}
      onReloadConfig={canManageConfig ? async () => (await reload()).config : undefined}
      onPatch={canManageConfig && section.patch_fields?.length ? async changes => {
        await save(id, changes, revision, snapshot?.patchRevision, true);
      } : undefined}
      onSave={async (plugin, config) => {
        const result = await save(plugin, config, revision, snapshot?.patchRevision);
        props.onNotify(t(result.applied === false ? 'settings.pending' : 'common.saved'));
      }}
    /></div></PluginSdkProvider>;
    if (sdk && view?.renderer === 'sandbox_iframe' && section.settings_asset_url) return <SandboxIframeHost
      pluginId={id} title={section.plugin_name} assetUrl={section.settings_asset_url} sdk={sdk} height={360} />;
    if (!section.schema && !inactive) return status(t('settings.unavailable'));
    return <SchemaSettingsRenderer
      pluginId={id} pluginName={section.plugin_name} description={section.description}
      scope={section.scope} schema={section.schema} uiSchema={section.ui_schema}
      secretFields={section.secret_fields} value={value} revision={revision}
      patchRevision={snapshot?.patchRevision} readOnly={!canManageConfig} onSave={save} onReload={reload}
      registerCloseGuard={registerCloseGuard}
      focusTarget={initialTarget}
      extraActions={sdk && Action ? <Action sdk={sdk} value={value} /> : undefined}
    />;
  }

  return <div data-testid="unified-settings-assembler" className="settings-assembler-host">
    <SlotEntryBoundary entryId={'settings:' + id}
      fallback={status(t('shell.viewIsolated'))}>
      <Suspense fallback={status(t('common.loading'))}>{content()}</Suspense>
    </SlotEntryBoundary>
  </div>;
}
