import { useEffect, useRef, useState } from 'react';

import { createVerifiedSignedSlotDocumentV2 } from './signedSlotDocument';

/** A signed slot resource without the renderer target, supplied by each host. */
export interface SignedSlotMountResourceV2 {
  readonly moduleRef: string;
  readonly digest: string;
  readonly source: string;
  readonly bytes: Uint8Array;
}

export type SignedSlotActionHandlerV2 = (id: string, payload?: Record<string, unknown>) => void;

/** Mount one digest-verified signed slot document; a null resource clears the frame. */
export function SignedSlotMountV2({
  resource,
  target,
  slotId,
  title,
  onAction,
  testId,
}: {
  readonly resource: SignedSlotMountResourceV2 | null;
  readonly target: 'web' | 'desktop-renderer';
  readonly slotId: string;
  readonly title: string;
  readonly onAction?: SignedSlotActionHandlerV2 | undefined;
  readonly testId?: string | undefined;
}) {
  const [verified, setVerified] = useState<{
    resource: SignedSlotMountResourceV2;
    html: string;
  } | null>(null);
  const frame = useRef<HTMLIFrameElement>(null);
  useEffect(() => {
    if (!resource || !onAction) return;
    const receive = (event: MessageEvent) => {
      if (!frame.current || event.source !== frame.current.contentWindow || event.origin !== 'null')
        return;
      const message = event.data;
      if (
        message?.source === 'memstack-plugin-slot' &&
        message.type === 'slot:action' &&
        message.action?.type === 'plugin.ui' &&
        typeof message.action.id === 'string' &&
        (message.action.payload === undefined ||
          (message.action.payload !== null &&
            typeof message.action.payload === 'object' &&
            !Array.isArray(message.action.payload)))
      ) {
        if (message.action.payload === undefined) onAction(message.action.id);
        else onAction(message.action.id, message.action.payload);
      }
    };
    window.addEventListener('message', receive);
    return () => window.removeEventListener('message', receive);
  }, [resource, onAction]);
  useEffect(() => {
    let cancelled = false;
    if (resource === null) return;
    void createVerifiedSignedSlotDocumentV2({ ...resource, target }, slotId).then((html) => {
      if (!cancelled && html !== null) setVerified({ resource, html });
    });
    return () => {
      cancelled = true;
    };
  }, [resource, target, slotId]);
  if (!verified || verified.resource !== resource) return null;
  return (
    <iframe
      ref={frame}
      title={title}
      data-testid={testId}
      sandbox="allow-scripts"
      srcDoc={verified.html}
    />
  );
}
