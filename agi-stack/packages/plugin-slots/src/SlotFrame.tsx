import { useCallback, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  decodeSlotPortMessageV2,
  encodeSlotPortMessageV2,
  matchesSlotBridgeIdentityV2,
  type SlotBridgeIdentityV2,
  type SlotPortActionV2,
} from './portProtocol';

interface Props {
  slotId: string;
  mountId: string;
  generationId: string;
  loadDocument: (identity: SlotBridgeIdentityV2) => string | null | Promise<string | null>;
  title: string;
  testId?: string | undefined;
  initPayload?: unknown;
  onAction?: ((action: SlotPortActionV2) => void) | undefined;
  onError?: ((reason: string) => void) | undefined;
  loading?: ReactNode;
  fallback: ReactNode;
  retryLabel?: string | undefined;
  autoSize?: boolean;
}

/** A fresh iframe owns each resource, authority generation and retry. */
export function SlotFrame(props: Props) {
  const [attempt, setAttempt] = useState(0);
  const { slotId, mountId, generationId, loadDocument } = props;
  const identity = useMemo(
    () => ({ slotId, mountId, generationId, instanceNonce: crypto.randomUUID() }),
    [slotId, mountId, generationId, loadDocument, attempt]
  );
  return (
    <FrameAttempt
      key={identity.instanceNonce}
      {...props}
      identity={identity}
      retry={() => setAttempt((value) => value + 1)}
    />
  );
}

function FrameAttempt(props: Props & { identity: SlotBridgeIdentityV2; retry: () => void }) {
  const { identity, loadDocument, initPayload } = props;
  const [html, setHtml] = useState<string | null>(null);
  const [phase, setPhase] = useState<'loading' | 'ready' | 'failed'>('loading');
  const [height, setHeight] = useState(32);
  const activePort = useRef<MessagePort | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const current = useRef(props);
  useLayoutEffect(() => {
    current.current = props;
  });

  const release = useCallback(() => {
    clearTimeout(timer.current);
    const port = activePort.current;
    activePort.current = null;
    if (port) {
      port.onmessage = port.onmessageerror = null;
      port.postMessage(encodeSlotPortMessageV2(identity, { type: 'slot:dispose' }));
      port.close();
    }
  }, [identity]);
  const fail = useCallback(
    (reason: string) => {
      release();
      setPhase('failed');
      current.current.onError?.(reason);
    },
    [release]
  );

  useLayoutEffect(() => {
    let live = true;
    const accept = (document: string | null) => {
      if (!live) return;
      if (document === null) fail('slot_document_invalid');
      else setHtml(document);
    };
    timer.current = setTimeout(() => {
      live = false;
      fail('slot_handshake_timeout');
    }, 4000);
    try {
      const document = loadDocument(identity);
      if (typeof document === 'string' || document === null) accept(document);
      else void document.then(accept, () => accept(null));
    } catch {
      accept(null);
    }
    return () => {
      live = false;
      release();
    };
  }, [identity, loadDocument, fail, release]);

  useLayoutEffect(() => {
    if (phase === 'ready')
      activePort.current?.postMessage(
        encodeSlotPortMessageV2(identity, { type: 'slot:init', payload: initPayload })
      );
  }, [identity, initPayload, phase]);

  function connect(frame: HTMLIFrameElement) {
    if (!frame.contentWindow || activePort.current) {
      fail('slot_frame_reloaded');
      return;
    }
    const { port1: port, port2 } = new MessageChannel();
    activePort.current = port;
    let ready = false;
    port.onmessage = (event) => {
      if (activePort.current !== port) return;
      const message = decodeSlotPortMessageV2(event.data);
      if (!message || !matchesSlotBridgeIdentityV2(message, identity)) return;
      switch (message.type) {
        case 'slot:ready':
          ready = true;
          clearTimeout(timer.current);
          setPhase('ready');
          break;
        case 'slot:action':
          if (ready) current.current.onAction?.(message.action);
          break;
        case 'slot:resize':
          if (ready && current.current.autoSize) setHeight(Math.min(600, message.height));
          break;
        case 'slot:error':
          fail(message.message);
          break;
      }
    };
    port.onmessageerror = () => {
      if (activePort.current === port) fail('slot_message_invalid');
    };
    port.start();
    port.postMessage(
      encodeSlotPortMessageV2(identity, {
        type: 'slot:hello',
        protocol: 2,
        versions: [2],
        capabilities: ['slot:init', 'slot:action', 'slot:resize'],
      })
    );
    // Only this opaque frame receives the capability. All further traffic uses the port.
    frame.contentWindow.postMessage(
      encodeSlotPortMessageV2(identity, { type: 'slot:connect' }),
      '*',
      [port2]
    );
  }

  if (phase === 'failed')
    return (
      <div role="status" data-testid={`plugin-slot-fallback-${identity.slotId}`}>
        {props.fallback}{' '}
        {props.retryLabel && (
          <button type="button" onClick={props.retry}>
            {props.retryLabel}
          </button>
        )}
      </div>
    );
  return (
    <>
      {phase === 'loading' && props.loading && <span role="status">{props.loading}</span>}
      {html !== null && (
        <iframe
          title={props.title}
          data-testid={props.testId}
          data-ready={phase === 'ready'}
          sandbox="allow-scripts"
          srcDoc={html}
          onLoad={(event) => connect(event.currentTarget)}
          style={props.autoSize ? { border: 'none', width: '100%', height } : undefined}
        />
      )}
    </>
  );
}
