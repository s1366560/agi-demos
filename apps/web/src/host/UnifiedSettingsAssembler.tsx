import { Suspense, useEffect, useRef, useState } from 'react';
import {
  clientPluginRegistry, createPluginUiSdk, disposePluginUiSdk, forSettingsEditor,
  type PluginSettingsViewProps, type PluginUiSdk,
} from '@/host/PluginUiSdk';
import { ExternalClientModuleHost } from '@/host/ExternalClientModuleHost';
import { SandboxIframeHost } from '@/host/SandboxIframeHost';
import { SchemaSettingsRenderer } from '@/host/SchemaSettingsRenderer';
import { useI18n } from '@/i18n/localeRuntime';
import { HttpError } from '@/services/httpBase';
import { hostApiClient, type ConfigSnapshot } from '@/services/hostApiClient';
import { SlotEntryBoundary } from '@/slots/SlotRegistry';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';

export interface UnifiedSettingsAssemblerProps extends
  Pick<PluginSettingsViewProps, 'initialTarget' | 'onClose' | 'registerCloseGuard' | 'canManageConfig'> {
  section: UiAssemblySettingsSectionDto;
  principal: PrincipalDto | null;
  makeSdk?: (id: string) => PluginUiSdk;
  inactive?: boolean;
  onNavigateView: (viewId: string) => void;
  onNotify: (message: string) => void;
  onRefreshAssembly: () => Promise<void>;
}

/** A single editor owns one versioned instance. Changing its identity destroys its draft. */
export function UnifiedSettingsAssembler(props: UnifiedSettingsAssemblerProps) {
  const { principal: p, section: s, canManageConfig, inactive } = props;
  const key = JSON.stringify([p?.tenant_id, p?.project_id, p?.user_id, s.plugin_id,
    p?.role, p?.permissions.slice().sort(), s.settings_view?.id, s.settings_asset_url, inactive, canManageConfig]);
  return <Editor key={key} {...props} />;
}

function Editor(props: UnifiedSettingsAssemblerProps) {
  const { section, canManageConfig, registerCloseGuard, initialTarget, inactive, onClose, makeSdk } = props;
  const id = section.plugin_id;
  const { t } = useI18n();
  const latest = useRef(props);
  latest.current = props;
  const refresh = () => {
    void Promise.resolve().then(() => latest.current.onRefreshAssembly())
      .catch(() => latest.current.onNotify(t('settings.refreshFailed')));
  };
  // Inactive instances never execute plugin code. Embedded editors own their fallback SDK.
  const [sdk] = useState(() => inactive ? null : makeSdk ? forSettingsEditor(makeSdk(id)) : createPluginUiSdk(id, {
    getPrincipal: () => latest.current.principal,
    navigate: view => latest.current.onNavigateView(view),
    notify: message => latest.current.onNotify(message),
    onSettingsUpdated: refresh,
  }));
  const [snapshot, setSnapshot] = useState<ConfigSnapshot>();
  const [failed, setFailed] = useState(false);
  const [attempt, retry] = useState(0);
  const needsRead = canManageConfig && !!section.schema && !section.settings_asset_url;
  const writing = useRef(false);
  const current = useRef(false);
  useEffect(() => {
    current.current = true;
    return () => {
      current.current = false;
      if (!makeSdk && sdk) queueMicrotask(() => {
        if (!current.current) disposePluginUiSdk(sdk);
      });
    };
  }, [makeSdk, sdk]);
  useEffect(() => registerCloseGuard?.(() => !writing.current), [registerCloseGuard]);

  useEffect(() => {
    if (!needsRead) return;
    const controller = new AbortController();
    void hostApiClient.getPluginConfigVersioned(id, controller.signal).then(result => {
      if (result.patchRevision == null) throw new Error('Missing profile revision');
      if (!controller.signal.aborted) setSnapshot(result);
    }).catch(() => { if (!controller.signal.aborted) setFailed(true); });
    return () => controller.abort();
  }, [id, needsRead, attempt]);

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
      return result;
    } catch (error) {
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
        refresh();
      }
      return result;
    } catch (error) {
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

  const view = section.settings_view;
  const viewId = id + ':' + view?.id;
  const Component = view?.renderer === 'client_module' && clientPluginRegistry.getSettingsView(viewId);
  const Action = !inactive && clientPluginRegistry.getSettingsAction(id);
  const value = snapshot?.config ?? section.value;
  const revision = snapshot?.revision ?? section.revision;

  function content() {
    if (sdk && Component) return <Component
      sdk={sdk} initialTarget={initialTarget?.viewId === viewId ? initialTarget : undefined}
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
    />;
    if (sdk && view?.renderer === 'client_module' && section.settings_asset_url) {
      return <ExternalClientModuleHost
        fullViewId={viewId}
        title={view.title || section.plugin_name}
        moduleUrl={section.settings_asset_url}
        sdk={sdk}
        host={{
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
          onNotify: props.onNotify,
          onAssemblyChanged: props.onRefreshAssembly,
          onCloseView: onClose,
        }}
      />;
    }
    if (sdk && section.settings_asset_url) return <SandboxIframeHost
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

  return <div data-testid="unified-settings-assembler">
    <SlotEntryBoundary entryId={'settings:' + id} onAbdicate={() => props.onNotify(t('shell.viewIsolated'))}
      fallback={status(t('shell.viewIsolated'))}>
      <Suspense fallback={status(t('common.loading'))}>{content()}</Suspense>
    </SlotEntryBoundary>
  </div>;
}
