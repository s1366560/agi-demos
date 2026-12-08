import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  encodeSlotPortMessageV2,
  SignedSlotMountV2,
  useHostLocale,
  type SlotBridgeIdentityV2,
} from '@agistack/plugin-slots';
import type { ReactElement } from 'react';

const slotBytes = new TextEncoder().encode(
  JSON.stringify({
    schema: 'memstack.slot-ui/1',
    title: 'Notes',
    actions: [{ id: 'save', label: 'Save note' }],
  })
);

async function slotDigest(value: Uint8Array): Promise<string> {
  const copy = new ArrayBuffer(value.byteLength);
  new Uint8Array(copy).set(value);
  const hashed = await crypto.subtle.digest('SHA-256', copy);
  return `sha256:${[...new Uint8Array(hashed)].map((item) => item.toString(16).padStart(2, '0')).join('')}`;
}

class Port {
  onmessage: ((event: MessageEvent) => void) | null = null;
  onmessageerror: (() => void) | null = null;
  postMessage = vi.fn();
  start = vi.fn();
  close = vi.fn();
}

const channels: Array<{ port1: Port; port2: Port }> = [];

type SlotInitMessage = { type: string; payload?: { locale?: string; theme?: string } };

function slotInitMessages(port: Port): SlotInitMessage[] {
  return port.postMessage.mock.calls
    .map(([data]) => data as SlotInitMessage)
    .filter((data) => data.type === 'slot:init');
}

describe('SignedSlotMountV2 locale delivery', () => {
  beforeEach(() => {
    channels.length = 0;
    vi.stubGlobal(
      'MessageChannel',
      class {
        port1 = new Port();
        port2 = new Port();
        constructor() {
          channels.push(this);
        }
      }
    );
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    document.documentElement.lang = '';
  });

  async function openSignedSlot(ui: ReactElement) {
    const view = render(ui);
    const frame = (await screen.findByTestId('signed-slot-frame')) as HTMLIFrameElement;
    const port = channels.at(-1)!.port1;
    if (!port.onmessage) fireEvent.load(frame);
    const identity = port.postMessage.mock.calls[0]![0] as SlotBridgeIdentityV2;
    act(() => {
      port.onmessage?.(
        new MessageEvent('message', {
          data: encodeSlotPortMessageV2(identity, { type: 'slot:ready' }),
        })
      );
    });
    return { view, frame, identity, port };
  }

  async function signedResource() {
    return {
      moduleRef: 'signed:sample.notes/settings',
      digest: await slotDigest(slotBytes),
      source: 'bundle://sample.notes/ui.json',
      bytes: slotBytes,
    };
  }

  it('delivers the live host language to the opened frame of the same generation', async () => {
    document.documentElement.lang = 'zh-CN';
    const resource = await signedResource();
    const { frame, port, view } = await openSignedSlot(
      <SignedSlotMountV2
        resource={resource}
        target="web"
        slotId="signed-business"
        title="signed-business-slot"
        testId="signed-slot-frame"
      />
    );
    expect(slotInitMessages(port)).toHaveLength(1);
    expect(slotInitMessages(port)[0]!.payload).toEqual({ locale: 'zh-CN', theme: 'light' });

    // jsdom delivers mutation observer callbacks on a macrotask, like real
    // browsers deliver their async observer queues.
    document.documentElement.lang = 'en';
    await waitFor(() => {
      expect(slotInitMessages(port).at(-1)!.payload).toEqual({ locale: 'en', theme: 'light' });
    });

    expect(slotInitMessages(port)).toHaveLength(2);
    expect(screen.getByTestId('signed-slot-frame')).toBe(frame);
    expect(port.close).not.toHaveBeenCalled();
    view.unmount();
  });

  it('delivers a fresh locale prop to the opened frame of the same generation', async () => {
    document.documentElement.lang = 'zh-CN';
    const resource = await signedResource();
    const mount = (locale: string | undefined) => (
      <SignedSlotMountV2
        resource={resource}
        target="web"
        slotId="signed-business"
        title="signed-business-slot"
        testId="signed-slot-frame"
        locale={locale}
      />
    );
    const { frame, port, view } = await openSignedSlot(mount('zh-CN'));
    expect(slotInitMessages(port)).toHaveLength(1);
    expect(slotInitMessages(port)[0]!.payload).toEqual({ locale: 'zh-CN', theme: 'light' });

    view.rerender(mount('en'));

    expect(slotInitMessages(port)).toHaveLength(2);
    expect(slotInitMessages(port).at(-1)!.payload).toEqual({ locale: 'en', theme: 'light' });
    expect(screen.getByTestId('signed-slot-frame')).toBe(frame);
    expect(port.close).not.toHaveBeenCalled();
    view.unmount();
  });
});

describe('useHostLocale', () => {
  afterEach(() => {
    document.documentElement.lang = '';
  });

  it('re-renders the caller with the host language as it changes', async () => {
    function Probe() {
      const locale = useHostLocale();
      return <p data-testid="host-locale-probe">{locale}</p>;
    }
    document.documentElement.lang = 'zh-CN';
    render(<Probe />);
    expect(screen.getByTestId('host-locale-probe')).toHaveTextContent('zh-CN');

    document.documentElement.lang = 'en';
    await waitFor(() => {
      expect(screen.getByTestId('host-locale-probe')).toHaveTextContent('en');
    });
  });
});