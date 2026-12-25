import { focusSurface } from '@/host/frame/focus';
import React, { Suspense, useCallback, useLayoutEffect, useRef, useState } from 'react';
import { ArrowUpRight, Bell, Boxes, Cpu, FolderCog, Globe, Radio, Shield, Sliders, Workflow, X } from 'lucide-react';
import { ConfirmDialog } from '@agistack/ui-primitives';
import { GeneralSettingsPane } from '@/host/settings/GeneralSettingsPane';
import type { NotificationPreferences } from '@/host/notifications/preferences';
import { NotificationSettingsPane } from '@/host/settings/NotificationSettingsPane';
import { canOpen, categoryOf, common, searchResult, targetOf, type Access } from '@/host/settings/catalog';
import { localizeSectionName } from '@/host/layout/viewLabels';
import { UnifiedSettingsAssembler, type UnifiedSettingsAssemblerProps } from '@/host/UnifiedSettingsAssembler';
import { useI18n } from '@/i18n/localeRuntime';
import { SlotEntryBoundary, SlotHost } from '@/slots/SlotRegistry';
import type { UiAssemblySettingsSectionDto as Section } from '@/generated/UiAssemblySettingsSectionDto';

const NetworkSecurityPane = React.lazy(() =>
  import('@/host/settings/NetworkSecurityPane').then(mod => ({ default: mod.NetworkSecurityPane })));
const Security = React.lazy(() =>
  import('@/host/HostSecurityAdminPanel').then(mod => ({ default: mod.HostSecurityAdminPanel })));
const Inspector = React.lazy(() =>
  import('@/host/HostEventRouteInspector').then(mod => ({ default: mod.HostEventRouteInspector })));

export type SettingsCloseGuard = () => boolean | string;

interface Props extends Omit<UnifiedSettingsAssemblerProps, 'section' | 'inactive' | 'canManageConfig'> {
  open: boolean;
  identity?: React.ReactNode;
  notificationPreferences?: NotificationPreferences;
  feedback?: string;
  initialCategory?: string;
  sections: Section[];
  generations?: Record<string, string>;
  inactiveSection?: Section;
  access?: Access;
  profile?: string;
  onClose: () => void;
}

export function SettingsModal(props: Props) {
  if (!props.open) return null;
  const p = props.principal;
  return <SettingsDialog key={JSON.stringify([p?.tenant_id, p?.project_id, p?.user_id])} {...props} />;
}

function SettingsDialog({ initialCategory = 'general', initialTarget, inactiveSection, sections, generations, principal, identity, feedback, notificationPreferences,
  access = {}, profile = 'local', onClose, onNavigateView, onNotify, onRefreshAssembly, makeSdk }: Props) {
  const { t } = useI18n();
  const ref = useRef<HTMLDialogElement>(null);
  const guards = useRef(new Set<SettingsCloseGuard>());
  const [leavePrompt, setLeavePrompt] = useState<{ message: string; proceed: () => void } | null>(null);
  const leavePromptRef = useRef(leavePrompt);
  leavePromptRef.current = leavePrompt;

  const registerCloseGuard = useCallback((guard: SettingsCloseGuard) => {
    guards.current.add(guard);
    return () => { guards.current.delete(guard); };
  }, []);

  const runGuarded = useCallback((proceed: () => void) => {
    let promptMessage: string | null = null;
    for (const guard of guards.current) {
      const result = guard();
      if (result === false) return;
      if (typeof result === 'string' && promptMessage === null) {
        promptMessage = result;
      }
    }
    if (promptMessage !== null) {
      setLeavePrompt({ message: promptMessage, proceed });
      return;
    }
    proceed();
  }, []);

  const close = useCallback(() => {
    runGuarded(onClose);
  }, [runGuarded, onClose]);

  const navigate = useCallback((view: string) => {
    runGuarded(() => {
      onClose();
      onNavigateView(view);
    });
  }, [runGuarded, onClose, onNavigateView]);

  useLayoutEffect(() => {
    const dialog = ref.current!;
    const previous = document.activeElement;
    if (dialog.showModal) dialog.showModal();
    else dialog.open = true;
    return () => {
      dialog.close?.();
      if (previous instanceof HTMLElement) queueMicrotask(() => focusSurface(previous));
    };
  }, []);

  useLayoutEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || leavePromptRef.current) return;
      if (e.key === 'Escape' || ((e.metaKey || e.ctrlKey) && e.key === ',')) {
        e.preventDefault();
        e.stopImmediatePropagation();
        close();
      }
    };
    window.addEventListener('keydown', onKey);
    const unbind = window.agistackDesktop?.onMenuCommand?.(command => {
      if (command === 'open-settings') close();
    });
    return () => {
      window.removeEventListener('keydown', onKey);
      unbind?.();
    };
  }, [close]);

  const [query, setQuery] = useState('');
  const term = query.trim().toLowerCase();
  const catalog = [...sections].sort((a, b) => (a.settings_view?.order ?? 0) - (b.settings_view?.order ?? 0));
  if (inactiveSection && access.can_manage_plugins && !sections.some(s => s.plugin_id === inactiveSection.plugin_id)) {
    catalog.push(inactiveSection);
  }
  const [selection, select] = useState(() => {
    const item = initialTarget
      ? catalog.find(s => targetOf(s) === initialTarget.viewId)
      : catalog.find(s => categoryOf(s) === initialCategory);
    if (!item && initialTarget) return { category: 'general', id: undefined, target: undefined };
    return { category: item ? categoryOf(item) : initialCategory, id: item?.plugin_id, target: initialTarget };
  });
  const entries = [
    { id: 'general', label: t('settings.cat.general'), icon: Sliders, keywords: 'general 通用 语言 language theme 外观 主题 font 字号 message 消息 shortcuts 快捷键' },
    ...(notificationPreferences ? [{ id: 'notifications', label: t('notice.title'), icon: Bell, keywords: 'notifications mute 通知 插件 静音' }] : []),
    { id: 'models', label: t('settings.cat.models'), icon: Cpu, keywords: 'models 模型 api key provider 提供商 目录' },
    { id: 'agent-loop', label: t('settings.cat.agentLoop'), icon: Workflow, keywords: 'agent 智能体 permissions 权限 预设 preset' },
    { id: 'workspace', label: t('settings.cat.workspace'), icon: FolderCog, keywords: 'workspace 工作区 目录 folder sandbox 沙箱 lsp 语言服务器' },
    { id: 'network', label: t('settings.cat.network'), icon: Globe, keywords: 'network 网络 安全 ssrf proxy 代理 白名单 黑名单 allowlist blocklist policy 策略' },
    ...catalog.filter(s => categoryOf(s).startsWith('section:')).map(s => ({
      id: categoryOf(s),
      label: localizeSectionName(t, s.plugin_id, s.plugin_name),
      icon: Sliders,
      keywords: s.plugin_name,
    })),
    { id: 'security', label: t('settings.cat.security'), icon: Shield, keywords: 'users security 用户 角色 租户 权限' },
    { id: 'inspector', label: t('settings.cat.inspector'), icon: Radio, keywords: 'events routes 事件 路由' },
    { id: 'plugins', label: t('settings.cat.plugins'), icon: Boxes, keywords: 'plugins 插件 市场' },
  ].filter(e => canOpen('host:' + e.id, access) && (!common.includes(e.id) || catalog.some(s => categoryOf(s) === e.id)));
  const group = catalog.filter(s => categoryOf(s) === selection.category);
  // Pin the selected instance even when lifecycle events reorder the catalog.
  const selected = group.find(s => s.plugin_id === selection.id);
  const entry = entries.find(e => e.id === selection.category);
  const category = selected ? selection.category
    : entry && !selection.id && !group.length ? entry.id : 'general';
  const title = category === 'plugin' ? t('settings.details') : entries.find(e => e.id === category)?.label;
  const choose = (cat: string, item?: Section, target?: Props['initialTarget']) => {
    if (cat === 'plugins') return navigate('host:plugins');
    const same = cat === category && (!item || selected === item);
    const applyChoice = () => {
      if (!same || target) {
        const next = item ?? catalog.find(s => categoryOf(s) === cat);
        select({ category: cat, id: next?.plugin_id, target });
      }
      setQuery('');
    };
    if (!same) {
      runGuarded(applyChoice);
      return;
    }
    applyChoice();
  };
  const related = catalog.filter(s => categoryOf(s) === 'plugin' && s.category === category);
  const results = term ? catalog.flatMap(section => searchResult(section, term) ?? []) : [];
  const visible = entries.filter(e => !term || (e.keywords + ' ' + e.label).toLowerCase().includes(term));
  const firstAdmin = visible.find(e => ['security', 'inspector', 'plugins'].includes(e.id));
  const label = (s: Section) => {
    const display = localizeSectionName(t, s.plugin_id, s.plugin_name);
    return catalog.some(other => other !== s && other.plugin_name === s.plugin_name)
      ? display + ' · ' + s.plugin_id : display;
  };
  const link = (s: Section) => <button key={s.plugin_id} type="button" className="btn ghost sm"
    onClick={() => choose(categoryOf(s), s)}>{label(s)}<ArrowUpRight size={12} /></button>;

  return <dialog ref={ref} className="settings-layer" aria-label={t('settings.title')} aria-modal="true"
    onCancel={e => { e.preventDefault(); if (!leavePromptRef.current) close(); }}>
    <div className="modal-backdrop" role="presentation" onClick={e => { if (e.target === e.currentTarget) close(); }}>
      <div className="settings-modal" data-testid="settings-modal">
        <aside className="settings-rail" aria-label={t('settings.title')}>
          <span className="settings-rail-title">{t('settings.title')}</span>
          <input type="search" className="text-input" value={query} placeholder={t('settings.search')}
            aria-label={t('settings.search')} onChange={e => setQuery(e.target.value)} />
          <nav className="settings-rail-nav">
            {visible.map(({ id, label, icon: Icon }, i) => <React.Fragment key={id}>
              {id === firstAdmin?.id && i > 0 &&
                <span className="settings-group-title">{t('settings.manage')}</span>}
              <button type="button" className={'settings-rail-btn' + (category === id ? ' active' : '')}
                aria-current={category === id ? 'page' : undefined} data-testid={'settings-cat-' + id}
                onClick={() => choose(id)}>
                <span className="settings-rail-btn-left"><Icon size={14} />{label}</span>
                {id === 'plugins' && <ArrowUpRight size={12} />}
              </button>
            </React.Fragment>)}
            {results.map(({section, target, label: field}) => <button key={section.plugin_id} type="button"
              className="btn ghost sm" onClick={() => choose(categoryOf(section), section, target)}>
              {field ? label(section) + ' / ' + field : label(section)}<ArrowUpRight size={12} />
            </button>)}
            {!visible.length && !results.length && <small>{t('settings.noSections')}</small>}
          </nav>
          <div className="settings-rail-footer">{t('settings.scopeTenant', { tenant: principal?.tenant_id ?? 'default', profile })}</div>
        </aside>
        <section className="settings-content">
          <header className="settings-content-header">
            <h2>{title}</h2>
            {feedback && <span role="status" className="host-settings-feedback">{feedback}</span>}
            <button type="button" className="btn ghost icon-only" aria-label={t('common.close')}
              onClick={close} data-testid="settings-close-btn"><X size={16} /></button>
          </header>
          {identity}
          <div className="settings-content-scroll" key={category}>
            {category === 'general' && <><GeneralSettingsPane /><SlotHost name="settings.section" props={{}} /></>}
            {category === 'notifications' && notificationPreferences &&
              <NotificationSettingsPane preferences={notificationPreferences} />}
            {selected && <>
              {category !== 'plugin' && group.length > 1 && !term && <div className="settings-targets">
                {group.map(s => <button key={s.plugin_id} className={'btn sm ' + (s === selected ? 'primary' : 'ghost')}
                  onClick={() => choose(category, s)}>{label(s)}</button>)}
              </div>}
              {selected === inactiveSection && <p>{t('settings.inactive')}</p>}
              <UnifiedSettingsAssembler key={generations?.[selected.plugin_id]} section={selected} principal={principal} makeSdk={makeSdk}
                inactive={selected === inactiveSection} canManageConfig={!!access.can_manage_plugins}
                initialTarget={selection.target} onClose={close} registerCloseGuard={registerCloseGuard}
                onNavigateView={navigate} onNotify={onNotify} onRefreshAssembly={onRefreshAssembly} />
              {!!related.length && <details><summary>{t('settings.more')}</summary>{related.map(link)}</details>}
            </>}
            {(category === 'network' || category === 'security' || category === 'inspector') &&
              <SlotEntryBoundary entryId={'settings:' + category}
                key={JSON.stringify(access)} fallback={<div role="alert" className="card">{t('shell.viewIsolated')}</div>}>
                <Suspense fallback={<span role="status">{t('common.loading')}</span>}>
                  {category === 'network' && <NetworkSecurityPane registerCloseGuard={registerCloseGuard} />}
                  {category === 'security' && <Security access={access} principal={principal} />}
                  {category === 'inspector' && <Inspector access={access} />}
                </Suspense>
              </SlotEntryBoundary>}
          </div>
        </section>
      </div>
    </div>
    <ConfirmDialog
      open={leavePrompt !== null}
      tone="danger"
      title={t('settings.discardTitle')}
      description={leavePrompt?.message}
      confirmLabel={t('settings.discardConfirm')}
      cancelLabel={t('common.cancel')}
      onCancel={() => setLeavePrompt(null)}
      onConfirm={() => {
        const action = leavePrompt?.proceed;
        setLeavePrompt(null);
        action?.();
      }}
    />
  </dialog>;
}
