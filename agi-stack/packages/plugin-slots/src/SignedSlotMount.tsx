import { useCallback, useMemo, useSyncExternalStore } from 'react';
import { SlotFrame } from './SlotFrame';
import type { SlotBridgeIdentityV2 } from './portProtocol';
import {
  createVerifiedSignedSlotDocumentV2,
  type SignedSlotResourceV2,
} from './signedSlotDocument';

export type SignedSlotDocument = Omit<SignedSlotResourceV2, 'target'>;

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

export interface SignedMountProps {
  resource: SignedSlotDocument | null;
  target: SignedSlotResourceV2['target'];
  generationId: string;
  locale?: string | undefined;
  onAction?: ((id: string, payload?: Record<string, unknown>) => void) | undefined;
  loading: string;
  unavailable: string;
  retry: string;
}

export function SignedSlotMount({
  resource,
  target,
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
  const title = target === 'web' ? 'signed-business-slot' : 'desktop-signed-business';
  return (
    <SlotFrame
      slotId={resource.moduleRef}
      mountId={target}
      generationId={generationId}
      loadDocument={loadDocument}
      title={title}
      testId={title}
      initPayload={appearance}
      loading={loading}
      fallback={unavailable}
      retryLabel={retry}
      onAction={(action) => {
        if (action.type !== 'plugin.ui') return;
        if (action.payload === undefined) onAction?.(action.id);
        else onAction?.(action.id, action.payload);
      }}
    />
  );
}
