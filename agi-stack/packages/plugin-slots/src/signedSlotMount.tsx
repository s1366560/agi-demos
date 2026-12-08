import { useCallback, useMemo, useSyncExternalStore } from 'react';
import { SlotFrame } from './SlotFrame';
import type { SlotBridgeIdentityV2 } from './portProtocol';
import {
  createVerifiedSignedSlotDocumentV2,
  type SignedSlotResourceV2,
} from './signedSlotDocument';

export type SignedSlotMountResourceV2 = Omit<SignedSlotResourceV2, 'target'>;

function subscribeAppearance(notify: () => void) {
  const observer = new MutationObserver(notify);
  observer.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ['lang', 'class', 'data-theme'],
  });
  return () => observer.disconnect();
}
function hostLocale() {
  return document.documentElement.lang || navigator.language;
}
function hostTheme() {
  const root = document.documentElement;
  return root.dataset.theme === 'dark' || root.classList.contains('dark') ? 'dark' : 'light';
}

/** Re-render the caller whenever the host document's language changes. */
export function useHostLocale(): string {
  return useSyncExternalStore(subscribeAppearance, hostLocale);
}

export type SignedSlotActionHandlerV2 = (id: string, payload?: Record<string, unknown>) => void;

export interface SignedMountProps {
  resource: SignedSlotMountResourceV2 | null;
  target: SignedSlotResourceV2['target'];
  slotId: string;
  title: string;
  testId?: string | undefined;
  generationId?: string;
  locale?: string | undefined;
  onAction?: SignedSlotActionHandlerV2 | undefined;
  loading?: string;
  unavailable?: string;
  retry?: string;
}

export function SignedSlotMountV2({
  resource,
  target,
  slotId,
  title,
  testId,
  generationId,
  locale,
  onAction,
  loading,
  unavailable,
  retry,
}: SignedMountProps) {
  const language = useSyncExternalStore(subscribeAppearance, hostLocale);
  const theme = useSyncExternalStore(subscribeAppearance, hostTheme);
  const appearance = useMemo(
    () => ({ locale: locale || language, theme }),
    [locale, language, theme]
  );
  const loadDocument = useCallback(
    (identity: SlotBridgeIdentityV2) =>
      resource && createVerifiedSignedSlotDocumentV2({ ...resource, target }, identity),
    [resource, target]
  );
  if (!resource) return null;
  return (
    <SlotFrame
      slotId={resource.moduleRef}
      mountId={slotId}
      generationId={generationId ?? resource.digest}
      loadDocument={loadDocument}
      title={title}
      testId={testId}
      initPayload={appearance}
      loading={loading}
      fallback={unavailable ?? title}
      retryLabel={retry}
      onAction={(action) => {
        if (action.type !== 'plugin.ui') return;
        if (action.payload === undefined) onAction?.(action.id);
        else onAction?.(action.id, action.payload);
      }}
    />
  );
}
