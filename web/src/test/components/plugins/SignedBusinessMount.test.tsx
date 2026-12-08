import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { SignedBusinessMount } from '@/components/plugins/SignedBusinessMount';

const bytes = new TextEncoder().encode(
  JSON.stringify({
    schema: 'memstack.slot-ui/1',
    title: 'Notes',
    actions: [{ id: 'save', label: 'Save note' }],
  })
);

async function digest(value: Uint8Array): Promise<string> {
  const copy = new ArrayBuffer(value.byteLength);
  new Uint8Array(copy).set(value);
  const hashed = await crypto.subtle.digest('SHA-256', copy);
  return `sha256:${[...new Uint8Array(hashed)].map((item) => item.toString(16).padStart(2, '0')).join('')}`;
}

describe('SignedBusinessMount', () => {
  it('shows a verified document and removes it when the package is cleared', async () => {
    const { rerender } = render(
      <SignedBusinessMount
        document={{
          moduleRef: 'signed:sample.notes/tool-result',
          digest: await digest(bytes),
          source: 'bundle://sample.notes/ui.json',
          bytes,
        }}
      />
    );
    expect(await screen.findByTestId('signed-business-slot')).toBeTruthy();
    await waitFor(() => {
      expect(screen.getByTestId('signed-business-slot').getAttribute('srcdoc')).toContain('Notes');
    });
    rerender(<SignedBusinessMount document={null} />);
    await waitFor(() => {
      expect(screen.queryByTestId('signed-business-slot')).toBeNull();
    });
  });
});

it('retires a signed port even when a new generation mounts identical bytes', async () => {
  const document = {
    moduleRef: 'signed:notes/settings',
    digest: await digest(bytes),
    source: 'bundle://notes/ui',
    bytes,
  };
  const onAction = vi.fn();
  const port = {
    onmessage: null as ((event: MessageEvent) => void) | null,
    start: vi.fn(),
    close: vi.fn(),
    postMessage: vi.fn(),
  };
  vi.stubGlobal(
    'MessageChannel',
    class {
      port1 = port;
      port2 = {};
    }
  );
  try {
    const mount = (generationId: string) => (
      <SignedBusinessMount document={document} generationId={generationId} onAction={onAction} />
    );
    const { rerender, unmount } = render(mount('first'));
    const frame = (await screen.findByTestId('signed-business-slot')) as HTMLIFrameElement;
    if (!port.onmessage) fireEvent.load(frame);
    const { source, slotId, mountId, instanceNonce, generationId } =
      port.postMessage.mock.calls[0]![0];
    const connect = { source, slotId, mountId, instanceNonce, generationId };
    const receive = port.onmessage!;
    const action = {
      type: 'slot:action',
      action: { type: 'plugin.ui', id: 'save', payload: { text: 'draft' } },
    };
    const send = (payload: object) =>
      act(() => receive(new MessageEvent('message', { data: { ...connect, ...payload } })));
    send(action);
    send({ type: 'slot:ready', generationId: 'previous' });
    send(action);
    expect(onAction).not.toHaveBeenCalled();
    send({ type: 'slot:ready' });
    send({ ...action, action: { ...action.action, payload: [] } });
    send(action);
    expect(onAction.mock.calls).toEqual([['save', { text: 'draft' }]]);
    rerender(mount('second'));
    expect(frame.isConnected).toBe(false);
    expect(port.close).toHaveBeenCalledOnce();
    expect(port.postMessage).toHaveBeenLastCalledWith({ ...connect, type: 'slot:dispose' });
    send(action);
    expect(await screen.findByTestId('signed-business-slot')).not.toBe(frame);
    unmount();
    send(action);
    expect(onAction).toHaveBeenCalledOnce();
  } finally {
    vi.unstubAllGlobals();
  }
});

it('removes the old frame while verifying replacement bytes with the same declared digest', async () => {
  const document = {
    moduleRef: 'signed:notes/settings',
    digest: await digest(bytes),
    source: 'bundle://notes/ui',
    bytes,
  };
  const { rerender } = render(<SignedBusinessMount document={document} />);
  const frame = await screen.findByTestId('signed-business-slot');
  rerender(<SignedBusinessMount document={{ ...document, bytes: new Uint8Array([1]) }} />);
  expect(frame.isConnected).toBe(false);
  expect(await screen.findByRole('button')).toBeVisible();
  expect(screen.queryByTestId('signed-business-slot')).toBeNull();
});

function slotAction(id: string, payload?: Record<string, unknown>) {
  return {
    source: 'memstack-plugin-slot',
    type: 'slot:action',
    action: { type: 'plugin.ui', id, ...(payload === undefined ? {} : { payload }) },
  };
}

function postMessage(source: MessageEventSource | null, origin: string, data: unknown) {
  window.dispatchEvent(new MessageEvent('message', { source, origin, data }));
}

describe('signed slot window compatibility', () => {
  it('keeps the slot empty when the digest does not match the bytes', async () => {
    render(
      <SignedBusinessMount
        document={{
          moduleRef: 'signed:sample.notes/tool-result',
          digest: `sha256:${'0'.repeat(64)}`,
          source: 'bundle://sample.notes/ui.json',
          bytes,
        }}
      />
    );
    await new Promise((resolve) => setTimeout(resolve, 25));
    expect(screen.queryByTestId('signed-business-slot')).toBeNull();
  });

  it('drops a replacement document whose bytes fail verification', async () => {
    const first = {
      moduleRef: 'signed:sample.notes/tool-result',
      digest: await digest(bytes),
      source: 'bundle://sample.notes/ui.json',
      bytes,
    };
    const { rerender } = render(<SignedBusinessMount document={first} />);
    expect(await screen.findByTestId('signed-business-slot')).toBeTruthy();
    const tampered = new Uint8Array(bytes);
    tampered[0] = 0x20;
    rerender(
      <SignedBusinessMount
        document={{
          moduleRef: 'signed:sample.notes/tool-result',
          digest: first.digest,
          source: 'bundle://sample.notes/ui.json',
          bytes: tampered,
        }}
      />
    );
    await new Promise((resolve) => setTimeout(resolve, 25));
    expect(screen.queryByTestId('signed-business-slot')).toBeNull();
  });

  it('ignores window actions even from its own sandboxed frame', async () => {
    const onAction = vi.fn();
    render(
      <SignedBusinessMount
        document={{
          moduleRef: 'signed:sample.notes/tool-result',
          digest: await digest(bytes),
          source: 'bundle://sample.notes/ui.json',
          bytes,
        }}
        onAction={onAction}
      />
    );
    const frame = (await screen.findByTestId('signed-business-slot')) as HTMLIFrameElement;
    await waitFor(() => {
      expect(frame.getAttribute('srcdoc')).toContain('Notes');
    });

    postMessage(window, 'null', slotAction('save'));
    expect(onAction).not.toHaveBeenCalled();
    postMessage(frame.contentWindow, 'https://attacker.example', slotAction('save'));
    expect(onAction).not.toHaveBeenCalled();
    postMessage(frame.contentWindow, 'null', {
      source: 'memstack-plugin-slot',
      type: 'slot:action',
      action: { type: 'settings.write', id: 'save' },
    });
    expect(onAction).not.toHaveBeenCalled();
    postMessage(frame.contentWindow, 'null', {
      source: 'memstack-plugin-slot',
      type: 'slot:action',
      action: { type: 'plugin.ui', id: 'save', payload: 'not-an-object' },
    });
    expect(onAction).not.toHaveBeenCalled();

    postMessage(frame.contentWindow, 'null', slotAction('save'));
    expect(onAction).not.toHaveBeenCalled();
    postMessage(frame.contentWindow, 'null', slotAction('save', { note: 'x' }));
    expect(onAction).not.toHaveBeenCalled();
  });

  it('stops listening once the package is cleared', async () => {
    const onAction = vi.fn();
    const document = {
      moduleRef: 'signed:sample.notes/tool-result',
      digest: await digest(bytes),
      source: 'bundle://sample.notes/ui.json',
      bytes,
    };
    const { rerender } = render(<SignedBusinessMount document={document} onAction={onAction} />);
    const frame = (await screen.findByTestId('signed-business-slot')) as HTMLIFrameElement;
    await waitFor(() => {
      expect(frame.getAttribute('srcdoc')).toContain('Notes');
    });
    rerender(<SignedBusinessMount document={null} onAction={onAction} />);
    await waitFor(() => {
      expect(screen.queryByTestId('signed-business-slot')).toBeNull();
    });
    postMessage(frame.contentWindow, 'null', slotAction('save'));
    expect(onAction).not.toHaveBeenCalled();
  });
});
