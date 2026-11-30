/**
 * The signed chat socket. Frames travel on the page command path.
 * There is no second WebSocket.
 */

import {
  getWebOperationAvailabilityV2,
  runWebOperationV2,
  type WebOperationContextV2,
} from '../operation';
import { chatSocket } from '../ports';

import type { ServerMessage, WebSocketStatus } from './messages';

export interface PageChatSocketOptions {
  onMessage?: (message: ServerMessage) => void;
  onReconnect?: () => void;
}

interface Listen {
  controller: AbortController;
  task: Promise<void>;
}

export class PageChatSocket {
  private status: WebSocketStatus = 'disconnected';
  private readonly statusListeners = new Set<(status: WebSocketStatus) => void>();
  private readonly retiredListeners = new Set<(context: WebOperationContextV2) => void>();
  private readonly listens = new Map<string, Listen>();
  private session: AbortController | null = null;
  private context: WebOperationContextV2 | undefined;
  private readonly onMessage?: (message: ServerMessage) => void;
  private readonly onReconnect?: () => void;

  constructor(options: PageChatSocketOptions = {}) {
    this.onMessage = options.onMessage;
    this.onReconnect = options.onReconnect;
  }

  connect(): Promise<void> {
    if (this.context && !this.session?.signal.aborted) {
      this.setStatus('connected');
      return Promise.resolve();
    }
    const session = new AbortController();
    this.session = session;
    const owner = getWebOperationAvailabilityV2().owner;
    const operation: WebOperationContextV2 = {
      owner,
      signal: session.signal,
      generation: { id: 'chat-socket' },
      check() {
        session.signal.throwIfAborted();
      },
      runChild: (work) => runWebOperationV2(work, { parent: operation }),
    };
    this.context = operation;
    this.setStatus('connected');
    this.emit({ type: 'connected' });
    return Promise.resolve();
  }

  async disconnect(): Promise<void> {
    this.stopListens();
    this.session?.abort();
    this.session = null;
    const context = this.context;
    this.context = undefined;
    this.setStatus('disconnected');
    if (context) {
      for (const listener of this.retiredListeners) listener(context);
    }
  }

  getStatus(): WebSocketStatus {
    return this.status;
  }

  isConnected(): boolean {
    return this.status === 'connected' && !!this.context && !this.session?.signal.aborted;
  }

  getOperationContext(): WebOperationContextV2 | undefined {
    if (!this.isConnected()) return undefined;
    return this.context;
  }

  onStatusChange(listener: (status: WebSocketStatus) => void): () => void {
    this.statusListeners.add(listener);
    listener(this.status);
    return () => this.statusListeners.delete(listener);
  }

  onRetired(listener: (context: WebOperationContextV2) => void): () => void {
    this.retiredListeners.add(listener);
    return () => this.retiredListeners.delete(listener);
  }

  send(message: Record<string, unknown>): boolean {
    if (!this.isConnected()) return false;
    const type = message.type;
    if (type === 'subscribe' && typeof message.conversation_id === 'string') {
      this.listen(message.conversation_id, message);
      return true;
    }
    if (type === 'unsubscribe' && typeof message.conversation_id === 'string') {
      this.listens.get(message.conversation_id)?.controller.abort();
      this.listens.delete(message.conversation_id);
      return true;
    }
    const conversationId =
      typeof message.conversation_id === 'string' ? message.conversation_id : undefined;
    void chatSocket(
      {
        action: 'send',
        ...(conversationId ? { conversation_id: conversationId } : {}),
        frame: message,
      },
      {
        signal: this.session?.signal,
        onEvent: (value) => this.emit(asMessage(value)),
      },
    )
      .then((value) => {
        if (value && typeof value === 'object') this.emit(asMessage(value));
      })
      .catch((error: unknown) => {
        this.emit({
          type: 'error',
          conversation_id: conversationId,
          data: { message: error instanceof Error ? error.message : 'chat_socket_failed' },
        });
      });
    return true;
  }

  private listen(conversationId: string, message: Record<string, unknown>): void {
    this.listens.get(conversationId)?.controller.abort();
    const controller = new AbortController();
    const parent = this.session?.signal;
    if (parent) {
      if (parent.aborted) controller.abort();
      else parent.addEventListener('abort', () => controller.abort(), { once: true });
    }
    const task = chatSocket(
      {
        action: 'subscribe',
        conversation_id: conversationId,
        from_time_us: typeof message.from_time_us === 'number' ? message.from_time_us : 0,
        from_counter: typeof message.from_counter === 'number' ? message.from_counter : 0,
      },
      {
        signal: controller.signal,
        onEvent: (value) => this.emit(asMessage(value, conversationId)),
      },
    )
      .then((value) => {
        if (value && typeof value === 'object') this.emit(asMessage(value, conversationId));
      })
      .catch(() => undefined)
      .then(() => {
        if (this.listens.get(conversationId)?.controller === controller) {
          this.listens.delete(conversationId);
          if (this.isConnected() && !controller.signal.aborted) this.onReconnect?.();
        }
      });
    this.listens.set(conversationId, { controller, task });
  }

  private stopListens(): void {
    for (const listen of this.listens.values()) listen.controller.abort();
    this.listens.clear();
  }

  private setStatus(status: WebSocketStatus): void {
    if (this.status === status) return;
    this.status = status;
    for (const listener of this.statusListeners) listener(status);
  }

  private emit(message: ServerMessage): void {
    const normalized =
      message.type === 'accepted'
        ? { ...message, type: 'ack', data: message.data ?? message }
        : message;
    this.onMessage?.(normalized);
  }
}

function asMessage(value: unknown, conversationId?: string): ServerMessage {
  if (value && typeof value === 'object' && 'type' in value && typeof value.type === 'string') {
    const message = value as ServerMessage;
    return conversationId && !message.conversation_id
      ? { ...message, conversation_id: conversationId }
      : message;
  }
  return { type: 'event', conversation_id: conversationId, data: value };
}
