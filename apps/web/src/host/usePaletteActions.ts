import { useMemo } from 'react';
import type { CommandAction } from '@/components/CommandPalette';
import { isSurfaceView } from '@/host/StandaloneView';
import { canOpen, categoryOf } from '@/host/settings/catalog';
import { useI18n } from '@/i18n/localeRuntime';
import type { PluginUiSdk } from '@/host/PluginUiSdk';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';

export interface PaletteSessionRef {
  readonly id: string;
  readonly title: string;
}

export interface UsePaletteActionsOptions {
  assembly: UiAssemblyDto;
  canvasViews: readonly UiAssemblyViewDto[];
  sections: UiAssemblyDto['settings_sections'];
  recentSessions: readonly PaletteSessionRef[];
  availableRightbar: boolean;
  makeSdk: (pluginId: string) => PluginUiSdk;
  onSelectSession: (sessionId: string) => void;
  onSelectView: (viewId: string) => void;
  onOpenSettings: (category: string) => void;
  onToggleRightbar: () => void;
  onNotify: (message: string) => void;
}

/** Builds Command Palette entries indexing sessions, plugin views, settings categories, and commands. */
export function usePaletteActions({
  assembly,
  canvasViews,
  sections,
  recentSessions,
  availableRightbar,
  makeSdk,
  onSelectSession,
  onSelectView,
  onOpenSettings,
  onToggleRightbar,
  onNotify,
}: UsePaletteActionsOptions): CommandAction[] {
  const { t } = useI18n();

  return useMemo<CommandAction[]>(() => {
    const items: CommandAction[] = [];

    for (const session of recentSessions) {
      items.push({
        id: `session:${session.id}`,
        group: t('palette.group.sessions'),
        label: session.title,
        keywords: `session chat ${session.id}`,
        run: () => {
          onSelectSession(session.id);
          const chatView = canvasViews.find((v) => v.view.id === 'chat');
          if (chatView) onSelectView(chatView.full_view_id);
        },
      });
    }

    for (const view of assembly.views) {
      if (isSurfaceView(view)) continue;
      items.push({
        id: `view:${view.full_view_id}`,
        group: t('palette.group.views'),
        label: view.view.title,
        keywords: `${view.plugin_id} ${view.view.id} ${view.full_view_id}`,
        run: () => onSelectView(view.full_view_id),
      });
    }

    for (const c of assembly.commands) {
      items.push({
        id: `plugin:${c.plugin_id}:${c.command.id}`,
        group: c.plugin_id || t('palette.group.commands'),
        label: c.command.title,
        keywords: c.command.keywords.join(' '),
        run: () => {
          if (c.command.view_id) {
            const target = c.command.view_id.includes(':')
              ? c.command.view_id
              : `${c.plugin_id}:${c.command.view_id}`;
            if (target.startsWith(c.plugin_id + ':')) onSelectView(target);
          }
          if (c.command.event_topic) {
            void makeSdk(c.plugin_id)
              .events.publish(c.command.event_topic, {})
              .catch(() => makeSdk(c.plugin_id).ui.notify(t('notice.failed')));
          }
        },
      });
    }

    if (availableRightbar) {
      items.push({
        id: 'host:rightbar',
        group: t('shell.hostPlatform'),
        label: t('shell.openRightSidebar'),
        keywords: 'rightbar files diff terminal split sidebar',
        run: onToggleRightbar,
      });
    }

    const settingsEntries: Array<[string, string, string, string]> = [
      ['host:settings', 'general', t('settings.title'), '设置 配置 外观 语言 settings config schema secrets theme language'],
      ['host:network', 'network', t('settings.cat.network'), '网络安全 network security ssrf proxy allowlist blocklist policy'],
      ['host:security', 'security', t('settings.cat.security'), '用户 权限 security tenants users roles api keys audit'],
      ['host:inspector', 'inspector', t('settings.cat.inspector'), '事件 路由 events bus routes inspector'],
    ];
    for (const [id, cat, label, keywords] of settingsEntries) {
      if (canOpen(id, assembly.host_access)) {
        items.push({
          id,
          group: t('palette.group.settings'),
          label,
          keywords,
          run: () => onOpenSettings(cat),
        });
      }
    }

    for (const cat of ['models', 'agent-loop', 'workspace'] as const) {
      if (sections.some((section) => categoryOf(section) === cat)) {
        const labelKey =
          cat === 'models'
            ? 'settings.cat.models'
            : cat === 'agent-loop'
              ? 'settings.cat.agentLoop'
              : 'settings.cat.workspace';
        items.push({
          id: `host:settings:${cat}`,
          group: t('palette.group.settings'),
          label: t(labelKey),
          keywords: `${cat} settings`,
          run: () => onOpenSettings(cat),
        });
      }
    }

    if (canOpen('host:plugins', assembly.host_access)) {
      items.push({
        id: 'host:plugins',
        group: t('shell.hostPlatform'),
        label: t('settings.cat.plugins'),
        keywords: '插件 市场 plugins market wasm mcp native',
        run: () => onSelectView('host:plugins'),
      });
    }

    return items;
  }, [
    assembly.commands,
    assembly.host_access,
    assembly.views,
    availableRightbar,
    canvasViews,
    makeSdk,
    onNotify,
    onOpenSettings,
    onSelectSession,
    onSelectView,
    onToggleRightbar,
    recentSessions,
    sections,
    t,
  ]);
}
