import { useEffect, useRef } from 'react';

import type { NotificationStore } from './notifications/store';
import { useI18n } from '@/i18n/localeRuntime';
import type { DesktopUpdateState, DesktopUpdaterBridge } from '@/types/desktop';

type NoticeChannel = ReturnType<NotificationStore['connect']>;
type TranslateFn = ReturnType<typeof useI18n>['t'];
type OpenSettingsFn = (category?: string) => void;

const SOURCE_ID = 'host.desktop-updater';
const NOTICE_ID = 'desktop-update';

function applyNotice(
  channel: NoticeChannel,
  updater: DesktopUpdaterBridge,
  state: DesktopUpdateState,
  t: TranslateFn,
  openSettings: OpenSettingsFn,
): void {
  if (state.phase === 'downloaded') {
    const version = state.downloadedVersion ?? state.availableVersion ?? state.currentVersion;
    channel.publishNotice({
      id: NOTICE_ID,
      title: t('update.notice.readyTitle', { version }),
      detail: t('update.notice.readyDetail'),
      action: {
        label: t('update.action.restart'),
        run: async () => { if ((await updater.installAndRestart()) === false) openSettings('general'); },
      },
    });
    return;
  }
  if (state.phase === 'available' && (state.capability === 'notify-only' || !state.preferences.autoDownload)) {
    const version = state.availableVersion ?? state.currentVersion;
    const isNotifyOnly = state.capability === 'notify-only';
    channel.publishNotice({
      id: NOTICE_ID,
      title: t('update.notice.availableTitle', { version }),
      detail: t(isNotifyOnly ? 'update.notice.availableDetailNotify' : 'update.notice.availableDetailManual'),
      action: isNotifyOnly
        ? {
            label: t('update.action.openRelease'),
            run: async () => { if ((await updater.openReleasePage()) === false) openSettings('general'); },
          }
        : {
            label: t('update.action.download'),
            run: () => { void updater.downloadUpdate().catch(() => {}); openSettings('general'); },
          },
    });
    return;
  }
  channel.withdrawNotice(NOTICE_ID, 'removed');
}

export function useDesktopUpdater(notices: NotificationStore, openSettings: OpenSettingsFn): void {
  const { t } = useI18n();
  const refs = useRef({
    t,
    openSettings,
    channel: null as NoticeChannel | null,
    updater: null as DesktopUpdaterBridge | null,
    state: null as DesktopUpdateState | null,
  });
  refs.current.t = t;
  refs.current.openSettings = openSettings;

  useEffect(() => {
    const updater = typeof window !== 'undefined' ? window.agistackDesktop?.updater : undefined;
    if (!updater) return;
    const controller = new AbortController();
    const channel = notices.connect(SOURCE_ID, controller.signal);
    Object.assign(refs.current, { channel, updater });
    let cancelled = false;
    let receivedPush = false;
    const sync = (next: DesktopUpdateState): void => {
      refs.current.state = next;
      applyNotice(channel, updater, next, refs.current.t, refs.current.openSettings);
    };
    const unsubscribe = updater.onStateChange((next) => { if (!cancelled) { receivedPush = true; sync(next); } });
    void updater.getState().then((initial) => { if (!cancelled && !receivedPush) sync(initial); }).catch(() => {});
    return () => {
      cancelled = true;
      Object.assign(refs.current, { channel: null, updater: null, state: null });
      unsubscribe();
      controller.abort();
    };
  }, [notices]);

  useEffect(() => {
    const { channel, updater, state } = refs.current;
    if (channel && updater && state) applyNotice(channel, updater, state, t, refs.current.openSettings);
  }, [t]);
}
